use std::{future::Future, time::Duration};

use burmalda_contracts::{Problem, Run};
use opentelemetry::{KeyValue, trace::FutureExt};
use tokio::{
    sync::Notify,
    time::{Instant, sleep, timeout, timeout_at},
};

use crate::{
    agent::{Agent, Invocation, ToolProvider, ToolSet, problem},
    store::Store,
    telemetry,
};

const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(100);
const TOOL_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn work(
    store: &Store,
    agent: &Agent,
    connector: &dyn ToolProvider,
    wake: &Notify,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    loop {
        if let Some(run) = store.claim().await? {
            let trace = telemetry::start_run(&run);
            tracing::info!(run_id = %run.id, session_id = %run.session_id, "run started");
            let result = execute(store, agent, connector, &run)
                .with_context(trace.context())
                .await;
            let error_code = result.as_ref().err().map(|error| error.code.clone());
            let status = store.finish(run.id, result).await?;
            store.control().stop(run.id).await;
            trace.attribute(KeyValue::new("burmalda.run.status", status.as_str()));
            trace.finish(error_code.as_deref());
            tracing::info!(run_id = %run.id, status = status.as_str(), ?error_code, "run finished");
        } else {
            wake.notified().await;
        }
    }
}

async fn execute(
    store: &Store,
    agent: &Agent,
    connector: &dyn ToolProvider,
    run: &Run,
) -> Result<String, Problem> {
    let invocation = Invocation {
        run_id: run.id,
        session_id: run.session_id,
    };
    let deadline = Instant::now() + agent.run_timeout();
    let check_cancel = || async { store.should_cancel(run.id).await.map_err(store_failure) };
    if check_cancel().await? {
        return Err(cancelled());
    }

    if store
        .control_binding(run.id)
        .await
        .map_err(store_failure)?
        .is_some()
    {
        let tools = bounded(
            deadline,
            &check_cancel,
            store.control().open(run.id, agent.supports_vision()),
        )
        .await?;
        let result = bounded(
            deadline.min(tools.deadline()),
            &check_cancel,
            agent.run_computer(invocation, store, run, &tools, &check_cancel),
        )
        .await;
        let _ = timeout(TOOL_CLOSE_TIMEOUT, tools.close()).await;
        result?;
        return Ok(tools.outcome().await);
    }

    let access = store.tool_access(run.id).await.map_err(store_failure)?;
    tracing::info!(run_id = %run.id, tool_access = %access, "run tool permissions loaded");
    let tools = bounded(
        deadline,
        &check_cancel,
        connector.open_scoped(invocation, access),
    )
    .await?;
    let result = bounded(
        deadline,
        &check_cancel,
        agent.run_persisted(
            invocation,
            store,
            run,
            access,
            tools.as_ref(),
            &check_cancel,
        ),
    )
    .await;
    if timeout(TOOL_CLOSE_TIMEOUT, tools.close()).await.is_err() {
        tracing::warn!(run_id = %run.id, "tool cleanup timed out");
    }
    result
}

async fn bounded<T, Check, F>(
    deadline: Instant,
    check_cancel: &Check,
    work: impl Future<Output = Result<T, Problem>>,
) -> Result<T, Problem>
where
    Check: Fn() -> F + Sync,
    F: Future<Output = Result<bool, Problem>> + Send,
{
    let cancellation = async {
        loop {
            if check_cancel().await? {
                return Err(cancelled());
            }
            sleep(CANCEL_POLL_INTERVAL).await;
        }
    };
    tokio::select! {
        biased;
        result = cancellation => result,
        result = timeout_at(deadline, work) => result.unwrap_or_else(|_| {
            Err(problem("run_timeout", "The run did not finish within its time limit."))
        }),
    }
}

fn cancelled() -> Problem {
    problem("cancelled", "The run was cancelled.")
}

pub(crate) fn store_failure(error: Box<dyn std::error::Error + Send + Sync>) -> Problem {
    tracing::error!(%error, "worker store operation failed");
    problem("internal", "Internal error.")
}
