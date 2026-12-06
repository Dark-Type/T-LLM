use burmalda_contracts::{Problem, Run};
use tokio::sync::Notify;

use crate::{
    agent::{Agent, Invocation, ToolProvider, problem},
    store::Store,
};

pub async fn work(
    store: &Store,
    agent: &Agent,
    connector: &dyn ToolProvider,
    wake: &Notify,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    loop {
        if let Some(run) = store.claim().await? {
            tracing::info!(run_id = %run.id, session_id = %run.session_id, "run started");
            let result = execute(store, agent, connector, &run).await;
            let error_code = result.as_ref().err().map(|error| error.code.clone());
            let status = store.finish(run.id, result).await?;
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
    let check_cancel = || async { store.should_cancel(run.id).await.map_err(store_failure) };
    if check_cancel().await? {
        return Err(problem("cancelled", "The run was cancelled."));
    }
    let tools = connector.open(invocation).await?;
    let result = async {
        let context = agent
            .prepare_history(store, run, invocation, tools.as_ref(), check_cancel)
            .await?;
        agent
            .run_with_context(
                invocation,
                context,
                run.input.clone(),
                tools.as_ref(),
                check_cancel,
            )
            .await
    }
    .await;
    tools.close().await;
    result
}

fn store_failure(error: Box<dyn std::error::Error + Send + Sync>) -> Problem {
    tracing::error!(%error, "worker store operation failed");
    problem("internal", "Internal error.")
}
