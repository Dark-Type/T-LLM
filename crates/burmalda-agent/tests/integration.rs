use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::State,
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
use burmalda_contracts::{
    Channel, CreateRun, CreateSession, Page, Run, RunStatus, Session, TOOL_ACCESS_HEADER,
};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};
use uuid::Uuid;

const TOKEN: &str = "test-owner-token-at-least-32-characters";

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let directory =
            Self(std::env::temp_dir().join(format!("burmalda-test-{}", Uuid::new_v4())));
        std::fs::create_dir(&directory.0).unwrap();
        directory
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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
async fn tool_access_is_authenticated_durable_and_bound_to_the_idempotency_key() {
    let directory = TestDir::new();
    let path = directory.0.join("permissions.sqlite3");
    let client = Client::new();
    let host = serve(http::router(
        Store::open(&path).unwrap(),
        TOKEN.into(),
        Arc::new(Notify::new()),
    ))
    .await;
    let session: Session = client
        .post(format!("{}/v1/sessions", host.url))
        .bearer_auth(TOKEN)
        .header("Idempotency-Key", "scope-session")
        .json(&json!({"title":"Permissions"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let submit = |origin: &str| {
        client
            .post(format!("{origin}/v1/sessions/{}/runs", session.id))
            .header("Idempotency-Key", "scope-run")
            .json(&json!({"input":"Check the workspace fixture.","channel":"api"}))
    };
    let scope = "workspace-read,workspace-shell";
    let malformed = submit(&host.url)
        .bearer_auth(TOKEN)
        .header(TOOL_ACCESS_HEADER, "unknown");
    assert_eq!(
        malformed.send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let duplicate = submit(&host.url)
        .bearer_auth(TOKEN)
        .header(TOOL_ACCESS_HEADER, "workspace-read")
        .header(TOOL_ACCESS_HEADER, "workspace-shell");
    assert_eq!(
        duplicate.send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let unauthorized = submit(&host.url).header(TOOL_ACCESS_HEADER, scope);
    assert_eq!(
        unauthorized.send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let duplicate_auth = submit(&host.url).bearer_auth(TOKEN).bearer_auth(TOKEN);
    assert_eq!(
        duplicate_auth.send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let posted: Run = submit(&host.url)
        .bearer_auth(TOKEN)
        .header(TOOL_ACCESS_HEADER, scope)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    drop(host);

    let store = Store::open(&path).unwrap();
    let host = serve(http::router(
        store.clone(),
        TOKEN.into(),
        Arc::new(Notify::new()),
    ))
    .await;
    let replay: Run = submit(&host.url)
        .bearer_auth(TOKEN)
        .header(TOOL_ACCESS_HEADER, "workspace-shell, workspace-read")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay.id, posted.id);
    assert_eq!(replay.status, RunStatus::Queued);
    assert_eq!(
        submit(&host.url)
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );

    for index in 1..64 {
        assert!(matches!(
            store
                .enqueue(
                    session.id,
                    index.to_string(),
                    CreateRun {
                        input: "Queued fixture".into(),
                        channel: Channel::Api,
                    }
                )
                .await
                .unwrap(),
            Submission::Accepted(_)
        ));
    }
    let another = client
        .post(format!("{}/v1/sessions/{}/runs", host.url, session.id))
        .bearer_auth(TOKEN)
        .header("Idempotency-Key", "queue-overflow")
        .json(&json!({"input":"Another fixture","channel":"api"}));
    assert_eq!(
        another.send().await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        submit(&host.url)
            .bearer_auth(TOKEN)
            .header(TOOL_ACCESS_HEADER, scope)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
}

#[cfg(unix)]
#[test]
fn sqlite_files_are_private_and_database_symlinks_are_rejected() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    let directory = TestDir::new();
    let path = directory.0.join("agent.sqlite3");
    drop(Store::open(&path).unwrap());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let store = Store::open(&path).unwrap();
    for name in ["agent.sqlite3", "agent.sqlite3-wal", "agent.sqlite3-shm"] {
        assert_eq!(
            fs::metadata(directory.0.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
    }
    drop(store);
    let link = directory.0.join("link.sqlite3");
    symlink(&path, &link).unwrap();
    assert!(Store::open(&link).is_err());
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
            .header(TOOL_ACCESS_HEADER, "external-mcp")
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
        let returned: Vec<_> = messages
            .iter()
            .filter(|msg| msg["role"] == "tool")
            .map(|msg| msg["tool_call_id"].as_str().unwrap())
            .collect();
        assert_eq!(
            returned,
            [
                "clock-1",
                "bad-json",
                "not-object",
                "bad-schema",
                "unlisted",
                "lookup-1"
            ]
        );
        let assistant_calls = messages
            .iter()
            .find_map(|msg| msg.get("tool_calls"))
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(
            assistant_calls
                .iter()
                .map(|call| call["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            returned
        );
        for (id, code) in [
            ("bad-json", "invalid_tool_arguments"),
            ("not-object", "invalid_tool_arguments"),
            ("bad-schema", "invalid_tool_arguments"),
            ("unlisted", "unknown_tool"),
        ] {
            let failed = messages
                .iter()
                .find(|msg| msg["tool_call_id"] == id)
                .unwrap();
            let failed: Value = serde_json::from_str(failed["content"].as_str().unwrap()).unwrap();
            assert_eq!(failed["ok"], false);
            assert_eq!(failed["error"]["code"], code);
        }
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
                {"type":"function","id":"bad-json","function":{"name":"mcp__test__lookup","arguments":"{"}},
                {"type":"function","id":"not-object","function":{"name":"mcp__test__lookup","arguments":"[]"}},
                {"type":"function","id":"bad-schema","function":{"name":"mcp__test__lookup","arguments":"{\"city\":12}"}},
                {"type":"function","id":"unlisted","function":{"name":"mcp__test__unlisted","arguments":"{}"}},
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
                json!({"tools":[{"name":"lookup","inputSchema":{
                    "type":"object",
                    "properties":{"city":{"$ref":"#/$defs/city"}},
                    "required":["city"],
                    "additionalProperties":false,
                    "$defs":{"city":{"type":"string"}}
                }}]}),
            ))
            .into_response()
        }
        "tools/call" => {
            assert_eq!(request["params"]["name"], "lookup");
            let city = request["params"]["arguments"]["city"].as_str().unwrap();
            assert_eq!(city, "Tomsk");
            let response = rpc_result(
                &request,
                json!({"content":[{"type":"text","text":city}],"structuredContent":{"found":true}}),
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
    let directory = TestDir::new();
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
    let review_id = Uuid::new_v4();
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        let action = json!({"kind":"shell_command","workspace":"/fixture","cwd":".",
            "command":"printf fixture","network":"none","timeout_seconds":10});
        db.execute("INSERT INTO action_approvals (id, run_id, call_id, tool, arguments, action, status, expires_at)
                    VALUES (?1, ?2, 'fixture-call', 'mcp__workspace__run_shell', ?3, ?4, 'approved', ?5)",
            rusqlite::params![review_id, interrupted.id, json!({"command":"printf fixture"}).to_string(),
                action.to_string(), chrono::Utc::now().timestamp_millis() + 90_000]).unwrap();
    }
    assert_eq!(
        store.run(interrupted.id).await.unwrap().unwrap().status,
        RunStatus::Running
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
    let db = rusqlite::Connection::open(&path).unwrap();
    let status: String = db
        .query_row(
            "SELECT status FROM action_approvals WHERE id = ?1",
            [review_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, "voided");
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

#[tokio::test]
async fn v1_cancel_stops_waiting_for_an_in_flight_mcp_tool() {
    let tool_started = Arc::new(Notify::new());
    let session_closed = Arc::new(Notify::new());
    let mcp = serve(
        Router::new()
            .route(
                "/mcp",
                post(slow_mcp_request).delete({
                    let session_closed = session_closed.clone();
                    move |headers: HeaderMap| {
                        let session_closed = session_closed.clone();
                        async move {
                            let status = mcp_disconnect(headers).await;
                            session_closed.notify_one();
                            status
                        }
                    }
                }),
            )
            .with_state(tool_started.clone()),
    )
    .await;
    let gateway = serve(Router::new().route("/v1/chat/completions", post(slow_tool_gateway))).await;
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
    let server = serve(http::router(store.clone(), TOKEN.into(), wake.clone())).await;
    let task = tokio::spawn(async move {
        worker::work(&store, &agent, &connector, &wake)
            .await
            .unwrap()
    });

    let api = format!("{}/v1", server.url);
    let client = Client::new();
    let session: Session = client
        .post(format!("{api}/sessions"))
        .bearer_auth(TOKEN)
        .header("Idempotency-Key", "cancel-session")
        .json(&json!({"title":"Cancellation"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let submit = || {
        client
            .post(format!("{api}/sessions/{}/runs", session.id))
            .bearer_auth(TOKEN)
            .header("Idempotency-Key", "slow-tool")
            .header(TOOL_ACCESS_HEADER, "external-mcp")
            .json(&json!({"input":"Look up Tomsk.","channel":"api"}))
    };
    let run: Run = submit()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), tool_started.notified())
        .await
        .expect("the MCP tool started");

    let cancel = || {
        client
            .post(format!("{api}/runs/{}/cancel", run.id))
            .bearer_auth(TOKEN)
    };
    let pending: Run = cancel()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pending.status, RunStatus::Cancelling);
    let finished = eventually_done(&client, &api, &run).await;
    assert_eq!(finished.status, RunStatus::Cancelled);
    assert!(finished.output.is_none() && finished.error.is_none());
    tokio::time::timeout(Duration::from_secs(2), session_closed.notified())
        .await
        .expect("the MCP session was closed");
    let replay: Run = submit()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay.id, run.id);
    assert_eq!(replay.status, RunStatus::Cancelled);
    let repeated_cancel: Run = cancel()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repeated_cancel.status, RunStatus::Cancelled);
    task.abort();
}

async fn slow_mcp_request(
    State(tool_started): State<Arc<Notify>>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    if request["method"] == "tools/call" {
        assert_eq!(request["params"]["arguments"]["city"], "Tomsk");
        tool_started.notify_one();
        std::future::pending().await
    } else {
        mcp_request(headers, Json(request)).await
    }
}

async fn slow_tool_gateway(Json(request): Json<Value>) -> Json<Value> {
    assert_eq!(
        request["messages"].as_array().unwrap().last().unwrap()["role"],
        "user"
    );
    Json(json!({"choices":[{"finish_reason":"tool_calls","message":{
        "role":"assistant", "content":null, "tool_calls":[
            {"type":"function","id":"slow-lookup","function":{"name":"mcp__test__lookup","arguments":"{\"city\":\"Tomsk\"}"}}
        ]
    }}]}))
}

const ORIGINAL_OWNER_MESSAGE: &str = "Remember ORIGINAL-TURN: my recovery codename is lantern-orbit, and my timezone is Europe/Riga. Check the clock.";
const TIMEZONE_SUMMARY: &str = "The owner uses Europe/Riga and has a recovery codename.";

#[tokio::test]
async fn compaction_and_vector_recall_survive_restart_and_chat_model_switch() {
    let gateway = serve(
        Router::new()
            .route("/v1/chat/completions", post(memory_chat))
            .route("/v1/embeddings", post(memory_embeddings)),
    )
    .await;
    let directory = TestDir::new();
    let database = directory.0.join("agent.sqlite3");
    let client = Client::new();

    let (api, task) = memory_backend(&database, &gateway.url, "initial-chat").await;
    let session = memory_session(&client, &api.url).await;
    let original_run = memory_send(&client, &api.url, session.id, ORIGINAL_OWNER_MESSAGE).await;
    for step in 1..=8 {
        memory_send(
            &client,
            &api.url,
            session.id,
            &format!("Unrelated turn {step}."),
        )
        .await;
    }
    let recall = memory_send(
        &client,
        &api.url,
        session.id,
        "Recall the recovery codename.",
    )
    .await;
    assert_eq!(recall.output.as_deref(), Some("lantern-orbit"));

    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    drop(api);

    let (api, task) = memory_backend(&database, &gateway.url, "switched-chat").await;
    let recall = memory_send(&client, &api.url, session.id, "Recall the timezone.").await;
    assert_eq!(recall.output.as_deref(), Some("Europe/Riga"));
    let other_session = memory_session(&client, &api.url).await;
    let recall = memory_send(
        &client,
        &api.url,
        other_session.id,
        "Recall the recovery codename across sessions.",
    )
    .await;
    assert_eq!(recall.output.as_deref(), Some("lantern-orbit"));

    let telegram_session = memory_session(&client, &api.url).await;
    let result = memory_send_from(
        &client,
        &api.url,
        telegram_session.id,
        "Recall the recovery codename in a fresh Telegram session.",
        Channel::Telegram,
    )
    .await;
    assert_eq!(
        result.output.as_deref(),
        Some("No relevant facts in this session.")
    );

    let saved: Run = client
        .get(format!("{}/v1/runs/{}", api.url, original_run.id))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved.input, ORIGINAL_OWNER_MESSAGE);
    assert_eq!(saved.output.as_deref(), Some("Saved your facts."));

    let db = rusqlite::Connection::open(&database).unwrap();
    let (model, bytes): (String, usize) = db
        .query_row(
            "SELECT model_id, length(vector) FROM memory_vectors WHERE run_id = ?1",
            [original_run.id],
            |row| Ok((row.get(0)?, row.get::<_, u32>(1)? as usize)),
        )
        .unwrap();
    assert_eq!((model.as_str(), bytes), ("qwen3-embedding:0.6b", 12));
    let round: String = db
        .query_row(
            "SELECT messages FROM run_tool_rounds WHERE run_id = ?1 AND round = 0",
            [original_run.id],
            |row| row.get(0),
        )
        .unwrap();
    let round: Value = serde_json::from_str(&round).unwrap();
    assert_eq!(round[0]["tool_calls"][0]["id"], round[1]["tool_call_id"]);
    task.abort();
}

async fn memory_backend(
    db: &std::path::Path,
    gateway: &str,
    model: &str,
) -> (Server, JoinHandle<()>) {
    let store = Store::open(db).unwrap();
    let wake = Arc::new(Notify::new());
    let api = serve(http::router(store.clone(), TOKEN.into(), wake.clone())).await;
    let gateway = LiteLlmGateway::new(
        &format!("{gateway}/v1"),
        "proxy-key".into(),
        model.into(),
        200,
    )
    .unwrap()
    .with_embeddings("burmalda-embedding".into(), "qwen3-embedding:0.6b".into());
    let task = tokio::spawn(async move {
        let agent = Agent::new(
            Arc::new(gateway),
            ContextLimits {
                prompt_bytes: 8_192,
                ..ContextLimits::default()
            },
        );
        let connector = McpConnector::new(vec![]).unwrap();
        worker::work(&store, &agent, &connector, &wake)
            .await
            .unwrap();
    });
    (api, task)
}

async fn memory_session(client: &Client, api: &str) -> Session {
    client
        .post(format!("{api}/v1/sessions"))
        .bearer_auth(TOKEN)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"title": "Memory fixture"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn memory_send(client: &Client, api: &str, session: Uuid, input: &str) -> Run {
    memory_send_from(client, api, session, input, Channel::Cli).await
}

async fn memory_send_from(
    client: &Client,
    api: &str,
    session: Uuid,
    input: &str,
    channel: Channel,
) -> Run {
    let run: Run = client
        .post(format!("{api}/v1/sessions/{session}/runs"))
        .bearer_auth(TOKEN)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"input":input, "channel":channel}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let result = eventually_done(client, &format!("{api}/v1"), &run).await;
    assert_eq!(result.status, RunStatus::Succeeded, "{:?}", result.error);
    result
}

async fn memory_chat(Json(request): Json<Value>) -> Json<Value> {
    let messages = request["messages"].as_array().unwrap();
    let system = messages[0]["content"].as_str().unwrap();
    let last = messages.last().unwrap();
    let input = last["content"].as_str().unwrap();
    if system.starts_with("Update the persisted conversation summary") {
        assert!(request.get("tools").is_none());
        let payload: Value = serde_json::from_str(input).unwrap();
        let records = payload["transcript"].as_array().unwrap();
        if records
            .iter()
            .any(|record| record["user"] == ORIGINAL_OWNER_MESSAGE)
        {
            assert_eq!(
                request["model"], "initial-chat",
                "the original turn must not be summarized again after restart"
            );
            let pair = records
                .iter()
                .find(|record| record["tool_call"]["id"] == "fact-clock")
                .unwrap();
            assert_eq!(pair["tool_result"]["tool_call_id"], "fact-clock");
            assert!(
                pair["tool_result"]["content"]
                    .as_str()
                    .unwrap()
                    .contains("\"utc\"")
            );
        } else {
            assert_eq!(payload["previous_summary"], TIMEZONE_SUMMARY);
        }
        return Json(text_completion(TIMEZONE_SUMMARY));
    }
    if last["role"] == "tool" {
        assert_eq!(last["tool_call_id"], "fact-clock");
        return Json(text_completion("Saved your facts."));
    }
    if input == ORIGINAL_OWNER_MESSAGE {
        return Json(
            json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant",
            "content":null,"tool_calls":[{"type":"function","id":"fact-clock",
                "function":{"name":"clock_utc","arguments":"{}"}}]}}]}),
        );
    }
    if input.starts_with("Unrelated") {
        if input == "Unrelated turn 1." {
            assert!(messages.windows(2).any(|pair| {
                pair[0]["tool_calls"][0]["id"] == "fact-clock"
                    && pair[1]["tool_call_id"] == "fact-clock"
            }));
        }
        return Json(text_completion("Acknowledged."));
    }
    if input == "Recall the recovery codename in a fresh Telegram session." {
        assert_eq!(
            messages.len(),
            2,
            "Telegram can only load memory for the selected session"
        );
        return Json(text_completion("No relevant facts in this session."));
    }

    assert!(
        !messages
            .iter()
            .any(|message| message["content"] == ORIGINAL_OWNER_MESSAGE)
    );
    assert!(!system.contains(TIMEZONE_SUMMARY));
    assert_eq!(messages[1]["role"], "assistant");
    let reference = messages[1]["content"].as_str().unwrap();
    let context: Value = serde_json::from_str(reference.lines().last().unwrap()).unwrap();
    if input.contains("timezone") {
        assert_eq!(request["model"], "switched-chat");
        assert_eq!(context["summary"], TIMEZONE_SUMMARY);
        assert_eq!(context["recalled_owner_messages"], json!([]));
        return Json(text_completion("Europe/Riga"));
    }
    let sources = context["recalled_owner_messages"].as_array().unwrap();
    assert_eq!(sources, &[json!(ORIGINAL_OWNER_MESSAGE)]);
    assert_eq!(
        context["summary"],
        if input.contains("across sessions") {
            ""
        } else {
            TIMEZONE_SUMMARY
        }
    );
    Json(text_completion("lantern-orbit"))
}

async fn memory_embeddings(headers: HeaderMap, Json(request): Json<Value>) -> Json<Value> {
    assert_eq!(headers[header::AUTHORIZATION], "Bearer proxy-key");
    assert!(headers.contains_key("traceparent"));
    assert_eq!(request["model"], "burmalda-embedding");
    let inputs = request["input"].as_array().unwrap();
    let query = inputs[0].as_str().unwrap();
    if query.contains("timezone") || query.contains("across sessions") {
        assert!(
            !inputs[1..].contains(&json!(ORIGINAL_OWNER_MESSAGE)),
            "the original vector must be reused"
        );
    }
    let rows: Vec<_> = inputs
        .iter()
        .enumerate()
        .rev()
        .map(|(index, input)| {
            let text = input.as_str().unwrap();
            let vector =
                if text == ORIGINAL_OWNER_MESSAGE || (index == 0 && text.contains("codename")) {
                    [3.0, 0.0, 0.0]
                } else if index == 0 && text.contains("timezone") {
                    [0.0, 0.0, 2.0]
                } else {
                    [0.0, 2.0, 0.0]
                };
            json!({"index":index,"embedding":vector})
        })
        .collect();
    Json(json!({"data":rows}))
}
