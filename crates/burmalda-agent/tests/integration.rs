use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use burmalda_agent::{
    agent::{Agent, ContextLimits},
    gateway::LiteLlmGateway,
    http,
    mcp::McpConnector,
    store::{Store, Submission},
    worker,
};
use burmalda_contracts::{Channel, CreateRun, CreateSession, Page, Run, RunStatus, Session};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};
use uuid::Uuid;

const TOKEN: &str = "test-owner-token-at-least-32-characters";

struct Server {
    url: String,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(router: Router) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Server { url, task }
}

async fn eventually_done(client: &Client, api: &str, run: &Run) -> Run {
    let url = format!("{api}/runs/{}", run.id);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let run: Run = client
                .get(&url)
                .bearer_auth(TOKEN)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            if run.status.is_terminal() {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("run reached a terminal state")
}

#[tokio::test]
async fn clients_share_queue_history_and_native_tool_results() {
    let mcp = serve(Router::new().route("/mcp", post(mcp_request).delete(mcp_disconnect))).await;
    let gateway = serve(Router::new().route("/v1/chat/completions", post(gateway_request))).await;
    let connector = McpConnector::new(
        serde_json::from_value(json!([{
            "id":"test","url":format!("{}/mcp", mcp.url),"tools":["lookup"]
        }]))
        .unwrap(),
    )
    .unwrap();
    let gateway = LiteLlmGateway::new(
        &format!("{}/v1", gateway.url),
        "proxy-key".into(),
        "alias".into(),
        200,
    )
    .unwrap();
    let agent = Agent::new(Arc::new(gateway), ContextLimits::default());
    let store = Store::open(":memory:").unwrap();
    let wake = Arc::new(Notify::new());
    let api_server = serve(http::router(store.clone(), TOKEN.into(), wake.clone())).await;
    let task = tokio::spawn(async move {
        worker::work(&store, &agent, &connector, &wake)
            .await
            .unwrap()
    });
    let api = format!("{}/v1", api_server.url);
    let desktop = Client::new();
    let android = Client::new();

    let sessions = format!("{api}/sessions");
    assert_eq!(
        desktop.get(&sessions).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let response = desktop
        .post(&sessions)
        .bearer_auth(TOKEN)
        .header("Idempotency-Key", "session")
        .json(&json!({"title":"Shared project"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let session: Session = response.json().await.unwrap();
    let runs = format!("{sessions}/{}/runs", session.id);

    let first = json!({"input":"Look up Tomsk and check the current time.","channel":"desktop"});
    let submit = |client: &Client, key: &str, body: &Value| {
        client
            .post(&runs)
            .bearer_auth(TOKEN)
            .header("Idempotency-Key", key)
            .json(body)
            .send()
    };
    let response = submit(&desktop, "desktop-send", &first).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let first_run: Run = response.json().await.unwrap();
    let replay: Run = submit(&android, "desktop-send", &first)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first_run.id, replay.id);
    let second = json!({"input":"Which city was that?","channel":"android"});
    assert_eq!(
        submit(&android, "desktop-send", &second)
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let second_run: Run = submit(&android, "android-send", &second)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let first_run = eventually_done(&android, &api, &first_run).await;
    assert_eq!(
        first_run.status,
        RunStatus::Succeeded,
        "{:?}",
        first_run.error
    );
    assert_eq!(first_run.output.as_deref(), Some("The city is Tomsk."));
    let second_run = eventually_done(&desktop, &api, &second_run).await;
    assert_eq!(
        second_run.status,
        RunStatus::Succeeded,
        "{:?}",
        second_run.error
    );
    assert_eq!(second_run.output.as_deref(), Some("Tomsk."));

    let response: Page<Run> = android
        .get(&runs)
        .query(&[("limit", "1")])
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response.items.len(), 1);
    assert_eq!(response.items[0].id, first_run.id);
    let cursor = response.next_cursor.unwrap();
    let response: Page<Run> = android
        .get(&runs)
        .query(&[("limit", "1"), ("cursor", &cursor)])
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response.items.len(), 1);
    assert_eq!(response.items[0].id, second_run.id);
    assert!(response.next_cursor.is_none());
    let budget = json!({"input":"Run after budget is exhausted.","channel":"cli"});
    let run: Run = submit(&desktop, "budget-send", &budget)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run = eventually_done(&desktop, &api, &run).await;
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.error.unwrap().code, "gateway_budget_exceeded");
    task.abort();
}

async fn gateway_request(headers: HeaderMap, Json(request): Json<Value>) -> Response {
    assert_eq!(headers[header::AUTHORIZATION], "Bearer proxy-key");
    assert!(headers.contains_key("traceparent"));
    assert_eq!(request["model"], "alias");
    assert_eq!(request["max_completion_tokens"], 200);
    let names: Vec<_> = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["clock_utc", "mcp__test__lookup"]);
    let messages = request["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    if last["role"] == "tool" {
        let clock = messages
            .iter()
            .find(|msg| msg["tool_call_id"] == "clock-1")
            .unwrap();
        let remote = messages
            .iter()
            .find(|msg| msg["tool_call_id"] == "lookup-1")
            .unwrap();
        let clock: Value = serde_json::from_str(clock["content"].as_str().unwrap()).unwrap();
        let remote: Value = serde_json::from_str(remote["content"].as_str().unwrap()).unwrap();
        assert!(clock["value"]["utc"].as_str().unwrap().ends_with('Z'));
        assert_eq!(remote["value"]["text"][0], "Tomsk");
        assert_eq!(remote["value"]["structured_content"]["found"], true);
        Json(text_completion("The city is Tomsk.")).into_response()
    } else if last["content"] == "Which city was that?" {
        assert_eq!(
            messages[messages.len() - 2]["content"],
            "The city is Tomsk."
        );
        Json(text_completion("Tomsk.")).into_response()
    } else if last["content"] == "Run after budget is exhausted." {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error":{"type":"budget_exceeded"}})),
        )
            .into_response()
    } else {
        Json(json!({"choices":[{"finish_reason":"tool_calls","message":{
            "role":"assistant", "content":null, "tool_calls":[
                {"type":"function","id":"clock-1","function":{"name":"clock_utc","arguments":"{}"}},
                {"type":"function","id":"lookup-1","function":{"name":"mcp__test__lookup","arguments":"{\"city\":\"Tomsk\"}"}}
            ]
        }}]})).into_response()
    }
}

fn text_completion(content: &str) -> Value {
    json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":content,"tool_calls":null}}]})
}

async fn mcp_request(headers: HeaderMap, Json(request): Json<Value>) -> Response {
    let method = request["method"].as_str().unwrap();
    if method == "initialize" {
        assert_eq!(request["params"]["protocolVersion"], "2025-11-25");
        assert!(!headers.contains_key("mcp-protocol-version"));
        return (
            [("mcp-session-id", "session-123")],
            Json(rpc_result(
                &request,
                json!({
                    "protocolVersion":"2025-11-25","capabilities":{"tools":{}}
                }),
            )),
        )
            .into_response();
    }
    assert_eq!(headers["mcp-session-id"], "session-123");
    assert_eq!(headers["mcp-protocol-version"], "2025-11-25");
    match method {
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" if request["params"]["cursor"].is_null() => Json(rpc_result(
            &request,
            json!({"tools":[{"name":"unlisted"}],"nextCursor":"next"}),
        ))
        .into_response(),
        "tools/list" => {
            assert_eq!(request["params"]["cursor"], "next");
            Json(rpc_result(
                &request,
                json!({"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}),
            ))
            .into_response()
        }
        "tools/call" => {
            assert_eq!(request["params"]["name"], "lookup");
            assert_eq!(request["params"]["arguments"]["city"], "Tomsk");
            let response = rpc_result(
                &request,
                json!({"content":[{"type":"text","text":"Tomsk"}],"structuredContent":{"found":true}}),
            );
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                format!("id: start\ndata:\n\ndata: {response}\n\n"),
            )
                .into_response()
        }
        other => panic!("unexpected method {other}"),
    }
}

fn rpc_result(request: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":request["id"],"result":result})
}

async fn mcp_disconnect(headers: HeaderMap) -> StatusCode {
    assert_eq!(headers["mcp-session-id"], "session-123");
    StatusCode::NO_CONTENT
}

#[tokio::test]
async fn interrupted_runs_are_not_replayed_and_queued_runs_survive_restart() {
    struct TestDir(PathBuf);
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let directory = TestDir(std::env::temp_dir().join(format!("burmalda-test-{}", Uuid::new_v4())));
    std::fs::create_dir(&directory.0).unwrap();
    let path = directory.0.join("agent.sqlite3");
    let store = Store::open(&path).unwrap();
    let Submission::Accepted(session) = store
        .create_session(
            "session".into(),
            CreateSession {
                title: "Recovery".into(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("session was rejected")
    };
    let submit = |store: Store, key: &'static str| async move {
        let Submission::Accepted(run) = store
            .enqueue(
                session.id,
                key.into(),
                CreateRun {
                    input: key.into(),
                    channel: Channel::Cli,
                },
            )
            .await
            .unwrap()
        else {
            panic!("run was rejected")
        };
        run
    };
    let interrupted = submit(store.clone(), "interrupted").await;
    let queued = submit(store.clone(), "queued").await;
    let cancelled = submit(store.clone(), "cancelled").await;
    assert_eq!(store.claim().await.unwrap().unwrap().id, interrupted.id);
    assert_eq!(
        store.cancel(interrupted.id).await.unwrap().unwrap().status,
        RunStatus::Cancelling
    );
    assert_eq!(
        store.cancel(cancelled.id).await.unwrap().unwrap().status,
        RunStatus::Cancelled
    );
    drop(store);

    let store = Store::open(&path).unwrap();
    let replay = submit(store.clone(), "interrupted").await;
    assert_eq!(replay.id, interrupted.id);
    assert_eq!(replay.status, RunStatus::Failed);
    assert_eq!(replay.error.unwrap().code, "interrupted");
    assert_eq!(store.claim().await.unwrap().unwrap().id, queued.id);
    assert_eq!(
        store.cancel(queued.id).await.unwrap().unwrap().status,
        RunStatus::Cancelling
    );
    assert_eq!(
        store
            .finish(queued.id, Ok("late result".into()))
            .await
            .unwrap(),
        RunStatus::Cancelled
    );
    assert!(
        store
            .run(queued.id)
            .await
            .unwrap()
            .unwrap()
            .output
            .is_none()
    );
    assert!(store.claim().await.unwrap().is_none());
}
