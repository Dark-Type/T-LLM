mod protocol;
mod runner;
mod workspace;

use std::{
    env,
    io::{self, Read},
    path::Path,
    sync::Arc,
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use protocol::{MAX_REQUEST_BYTES, Operation, WORKSPACE, problem};
use runner::Runner;
use workspace::Workspace;

const MCP_VERSION: &str = "2025-11-25";
const PORT: u16 = 8090;

#[derive(Clone)]
struct ServerState {
    token: Arc<str>,
    runner: Arc<Runner>,
}

#[derive(Deserialize)]
struct Rpc {
    jsonrpc: String,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match env::args().nth(1).as_deref() {
        Some("operation") => {
            let request = read_operation()?;
            let workspace_path = Path::new(WORKSPACE);
            let workspace = Workspace::open(workspace_path);
            if let Operation::RunShell { command, cwd, .. } = request {
                match workspace
                    .and_then(|workspace| workspace.shell(&command, &cwd, workspace_path))
                {
                    Ok(code) => std::process::exit(code),
                    Err(error) => {
                        eprintln!("{}: {}", error.code, error.message);
                        std::process::exit(125);
                    }
                }
            }
            let output_limit = request.output_limit();
            let outcome = workspace.and_then(|workspace| workspace.apply(request));
            let output = serde_json::to_vec(&outcome)?;
            if output.len() > output_limit {
                let error: Result<Value, _> = Err(problem(
                    "sandbox_output_limit",
                    "Narrow the workspace request to fit the output limit.",
                ));
                println!("{}", serde_json::to_string(&error)?);
            } else {
                println!("{}", std::str::from_utf8(&output)?);
            }
        }
        Some("probe") => {
            std::net::TcpStream::connect(("127.0.0.1", PORT))?;
        }
        None => {
            let token = env::var("ADLAMRUB_SANDBOX_TOKEN")?;
            if token.len() < 32 || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err(
                    "ADLAMRUB_SANDBOX_TOKEN must contain at least 32 visible ASCII characters"
                        .into(),
                );
            }
            let state = ServerState {
                token: token.into(),
                runner: Arc::new(Runner::from_env().await?),
            };
            let router = Router::new()
                .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
                .route("/mcp", post(rpc))
                .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
                .with_state(state);
            let listener = tokio::net::TcpListener::bind(("0.0.0.0", PORT)).await?;
            axum::serve(listener, router).await?;
        }
        _ => return Err("unknown sandbox mode".into()),
    }
    Ok(())
}

fn read_operation() -> Result<Operation, Box<dyn std::error::Error + Send + Sync>> {
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_REQUEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err("sandbox input is too large".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

async fn rpc(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(request): Json<Rpc>,
) -> Response {
    let authorized = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|token| bool::from(token.as_bytes().ct_eq(state.token.as_bytes())));
    if !authorized {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if request.jsonrpc != "2.0" {
        return rpc_error(request.id, -32600, "Expected JSON-RPC 2.0");
    }
    if request.method == "notifications/initialized" && request.id.is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let Some(id) = request.id else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match request.method.as_str() {
        "initialize" => json!({
            "protocolVersion":MCP_VERSION, "capabilities":{"tools":{}},
            "serverInfo":{"name":"adlamrub-workspace","version":env!("CARGO_PKG_VERSION")},
        }),
        "tools/list" => json!({"tools":protocol::tools(state.runner.has_compiler())}),
        "tools/call" | "adlamrub/previewAction" => {
            let mut params = request.params;
            let Some(fields) = params.as_object_mut() else {
                return rpc_error(Some(id), -32602, "Invalid tool arguments");
            };
            fields.entry("arguments").or_insert_with(|| json!({}));
            let binding = fields.remove("approval_binding");
            let Ok(operation) = serde_json::from_value(params) else {
                return rpc_error(Some(id), -32602, "Invalid tool arguments");
            };
            let outcome = if request.method == "adlamrub/previewAction" {
                state.runner.preview(operation).await
            } else if operation.requires_approval()
                && !state
                    .runner
                    .valid_binding(&operation, binding.as_ref().and_then(Value::as_str))
            {
                Err(problem(
                    "approval_binding_invalid",
                    "The reviewed workspace action no longer matches the runner or its arguments.",
                ))
            } else {
                state.runner.run(operation).await
            };
            match outcome {
                Ok(output) => json!({"content":[],"structuredContent":output,"isError":false}),
                Err(error) => json!({
                    "content":[{"type":"text","text":error.message}],
                    "structuredContent":{"error":error},"isError":true,
                }),
            }
        }
        _ => return rpc_error(Some(id), -32601, "Unknown method"),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
}

fn rpc_error(id: Option<Value>, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).into_response()
}
