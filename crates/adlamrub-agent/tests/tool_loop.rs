use std::{
    collections::VecDeque,
    future::pending,
    sync::{Arc, Mutex},
    time::Duration,
};

use adlamrub_agent::{
    agent::{
        Agent, Completion, ContextLimits, ExecutionLimits, Invocation, Message, ModelGateway,
        ToolCall, ToolFunction, ToolKind, ToolRequest, ToolSet, ToolSpec,
    },
    mcp::McpConnector,
    store::{Store, Submission},
    worker,
};
use adlamrub_contracts::{Channel, CreateRun, CreateSession, Problem, RunStatus};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Notify;
use uuid::Uuid;

#[derive(Default)]
struct ScriptedGateway {
    completions: Mutex<VecDeque<Completion>>,
    seen: Mutex<Vec<Vec<Message>>>,
}

impl ScriptedGateway {
    fn new(completions: impl Into<VecDeque<Completion>>) -> Arc<Self> {
        Arc::new(Self {
            completions: Mutex::new(completions.into()),
            ..Self::default()
        })
    }
}

#[async_trait]
impl ModelGateway for ScriptedGateway {
    async fn complete(
        &self,
        _: Invocation,
        messages: &[Message],
        _: &[ToolSpec],
    ) -> Result<Completion, Problem> {
        self.seen.lock().unwrap().push(messages.to_vec());
        let completion = self.completions.lock().unwrap().pop_front();
        match completion {
            Some(completion) => Ok(completion),
            None => pending().await,
        }
    }
}

struct TestTools {
    specs: Vec<ToolSpec>,
    calls: Mutex<Vec<String>>,
}

impl TestTools {
    fn new(names: &[&str]) -> Self {
        Self {
            specs: names
                .iter()
                .map(|name| ToolSpec {
                    name: (*name).into(),
                    description: String::new(),
                    parameters: json!({"type":"object","additionalProperties":false}),
                })
                .collect(),
            calls: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl ToolSet for TestTools {
    fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    async fn call(&self, request: ToolRequest<'_>) -> Result<Value, Problem> {
        self.calls.lock().unwrap().push(request.call_id.into());
        match request.name {
            "large" => Ok(json!({"text": "🙂".repeat(5 * 1024)})),
            "slow" => pending().await,
            _ => Ok(json!("ok")),
        }
    }
}

fn model_calls(calls: &[(&str, &str)]) -> Completion {
    Completion {
        content: None,
        tool_calls: calls
            .iter()
            .map(|(id, name)| ToolCall {
                id: (*id).into(),
                kind: ToolKind::Function,
                function: ToolFunction {
                    name: (*name).into(),
                    arguments: "{}".into(),
                },
            })
            .collect(),
    }
}

async fn run(agent: &Agent, tools: &dyn ToolSet) -> Result<String, Problem> {
    agent
        .run(
            Invocation {
                session_id: Uuid::new_v4(),
                run_id: Uuid::new_v4(),
            },
            Vec::new(),
            "Use the tools.".into(),
            tools,
            || async { Ok(false) },
        )
        .await
}

#[tokio::test]
async fn oversized_and_timed_out_tools_return_errors_with_the_original_call_ids() {
    let gateway = ScriptedGateway::new([
        model_calls(&[("size-1", "large"), ("slow-1", "slow"), ("ok-1", "normal")]),
        Completion {
            content: Some("Finished.".into()),
            tool_calls: Vec::new(),
        },
    ]);
    let agent = Agent::new(gateway.clone(), ContextLimits::default()).with_execution_limits(
        ExecutionLimits {
            tool_timeout: Duration::from_millis(30),
            ..ExecutionLimits::default()
        },
    );
    let tools = TestTools::new(&["large", "slow", "normal"]);

    assert_eq!(run(&agent, &tools).await.unwrap(), "Finished.");
    let seen = gateway.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let observations: Vec<_> = seen[1]
        .iter()
        .filter_map(|message| match message {
            Message::Tool {
                tool_call_id,
                content,
            } => Some((
                tool_call_id.as_str(),
                serde_json::from_str::<Value>(content).unwrap(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        observations,
        [
            (
                "size-1",
                json!({"ok":false,"error":{"code":"tool_output_limit","message":"Tool output exceeded 16 KiB."}})
            ),
            (
                "slow-1",
                json!({"ok":false,"error":{"code":"tool_timeout","message":"The tool did not finish within its time limit."}})
            ),
            ("ok-1", json!({"ok":true,"value":"ok"})),
        ]
    );
    assert_eq!(*tools.calls.lock().unwrap(), ["size-1", "slow-1", "ok-1"]);
}

#[tokio::test]
async fn a_batch_cannot_execute_twice_or_on_the_last_model_round() {
    let tools = TestTools::new(&["normal"]);
    let gateway = ScriptedGateway::new([model_calls(&[("same", "normal"), ("same", "normal")])]);
    let agent = Agent::new(gateway, ContextLimits::default());
    assert_eq!(
        run(&agent, &tools).await.unwrap_err().code,
        "invalid_model_response"
    );

    let gateway = ScriptedGateway::new([model_calls(&[("last", "normal")])]);
    let agent = Agent::new(
        gateway.clone(),
        ContextLimits {
            model_rounds: 1,
            ..ContextLimits::default()
        },
    );
    assert_eq!(
        run(&agent, &tools).await.unwrap_err().code,
        "model_round_limit"
    );
    assert_eq!(gateway.seen.lock().unwrap().len(), 1);
    assert!(tools.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn invalid_tool_catalogs_are_rejected_before_the_model_sees_them() {
    let gateway = ScriptedGateway::new([]);
    let agent = Agent::new(gateway.clone(), ContextLimits::default());
    let tools = TestTools::new(&["same", "same"]);
    assert_eq!(
        run(&agent, &tools).await.unwrap_err().code,
        "invalid_tool_catalog"
    );

    let mut tools = TestTools::new(&["external_schema"]);
    tools.specs[0].parameters = json!({"$ref":"https://schema.example.invalid/input"});
    assert_eq!(
        run(&agent, &tools).await.unwrap_err().code,
        "invalid_tool_catalog"
    );
    assert!(gateway.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_worker_deadline_covers_the_model_call() {
    let gateway = ScriptedGateway::new([]);
    let agent = Agent::new(gateway.clone(), ContextLimits::default()).with_execution_limits(
        ExecutionLimits {
            run_timeout: Duration::from_millis(150),
            ..ExecutionLimits::default()
        },
    );
    let connector = McpConnector::new(Vec::new()).unwrap();
    let store = Store::open(":memory:").unwrap();
    let Submission::Accepted(session) = store
        .create_session(
            "deadline-session".into(),
            CreateSession {
                title: "Deadline".into(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("session was rejected")
    };
    let Submission::Accepted(run) = store
        .enqueue(
            session.id,
            "deadline-run".into(),
            CreateRun {
                input: "Wait.".into(),
                channel: Channel::Api,
            },
        )
        .await
        .unwrap()
    else {
        panic!("run was rejected")
    };

    let worker_store = store.clone();
    let task = tokio::spawn(async move {
        worker::work(&worker_store, &agent, &connector, &Notify::new())
            .await
            .unwrap()
    });
    let finished = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = store.run(run.id).await.unwrap().unwrap();
            if state.status.is_terminal() {
                break state;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the worker released a stalled run");
    assert_eq!(finished.status, RunStatus::Failed);
    assert_eq!(finished.error.unwrap().code, "run_timeout");
    assert_eq!(gateway.seen.lock().unwrap().len(), 1);
    task.abort();
}
