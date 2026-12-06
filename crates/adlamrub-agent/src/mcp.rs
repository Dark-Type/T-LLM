use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use adlamrub_contracts::{Problem, ToolAccess, ToolScope, WORKSPACE_TOOLS};
use async_trait::async_trait;
use chrono::{SecondsFormat, Utc};
use eventsource_stream::Eventsource;
use futures_util::{StreamExt, future::join_all, pin_mut};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url, header};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout;
use uuid::Uuid;

use crate::{
    agent::{Invocation, PreparedAction, ToolProvider, ToolRequest, ToolSet, ToolSpec, problem},
    approvals,
    registry::MAX_REGISTERED_TOOLS,
    transport,
};

const PROTOCOL: &str = "2025-11-25";
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(8);
const SESSION_HEADER: &str = "mcp-session-id";
const VERSION_HEADER: &str = "mcp-protocol-version";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    id: String,
    url: String,
    #[serde(default)]
    bearer_token: Option<String>,
    tools: Vec<String>,
    #[serde(skip)]
    workspace: bool,
}

impl McpConfig {
    pub fn workspace(url: String, bearer_token: String) -> Self {
        Self {
            id: "workspace".into(),
            url,
            bearer_token: Some(bearer_token),
            tools: WORKSPACE_TOOLS
                .iter()
                .copied()
                .chain(["compile_saved_rust"])
                .map(str::to_owned)
                .collect(),
            workspace: true,
        }
    }

    fn scope(&self, name: &str) -> Option<ToolScope> {
        if !self.workspace {
            return Some(ToolScope::ExternalMcp);
        }
        workspace_scope(name)
    }
}

fn workspace_scope(name: &str) -> Option<ToolScope> {
    match name {
        "tree" | "read_text" | "instructions" | "skills_list" | "skill_activate" => {
            Some(ToolScope::WorkspaceRead)
        }
        "write_text" => Some(ToolScope::WorkspaceWrite),
        "run_shell" | "compile_saved_rust" => Some(ToolScope::WorkspaceShell),
        _ => None,
    }
}

pub struct McpConnector {
    http: Client,
    servers: Vec<(McpConfig, Url)>,
}

impl McpConnector {
    pub fn new(config: Vec<McpConfig>) -> Result<Self, Box<dyn std::error::Error>> {
        if config.len() > 8 {
            return Err("configure at most eight MCP servers".into());
        }
        let mut ids = HashSet::new();
        let mut servers = Vec::new();
        for config in config {
            if config.id.len() > 20
                || !safe_name(&config.id)
                || (config.id == "workspace" && !config.workspace)
                || !ids.insert(config.id.clone())
                || config.tools.is_empty()
            {
                return Err(
                    "each MCP server needs a unique safe ID and a nonempty tool allowlist".into(),
                );
            }
            for tool in &config.tools {
                if !safe_name(tool) || model_name(&config.id, tool).len() > 64 {
                    return Err("an MCP tool alias would be invalid for model tool calling".into());
                }
            }
            let url = transport::endpoint(&config.url)?;
            servers.push((config, url));
        }
        Ok(Self {
            http: transport::client()?,
            servers,
        })
    }

    async fn open_toolbox(&self, access: ToolAccess) -> Result<Toolbox, Problem> {
        let mut toolbox = Toolbox {
            specs: vec![ToolSpec {
                name: "clock_utc".into(),
                description: "Read the current UTC date and time.".into(),
                parameters: json!({"type":"object","properties":{},"additionalProperties":false}),
            }],
            remote: HashMap::new(),
            sessions: Vec::new(),
        };
        for (config, url) in &self.servers {
            let first_tool = toolbox.specs.len();
            let index = toolbox.sessions.len();
            let discovery = timeout(
                DISCOVERY_TIMEOUT,
                self.discover_server(&mut toolbox, config, url, access),
            )
            .await
            .unwrap_or_else(|_| Err(mcp_error("MCP tool discovery timed out.")));
            if let Err(error) = discovery {
                tracing::warn!(server = %config.id, code = %error.code, "MCP catalog unavailable");
                if !access.asks() {
                    toolbox.close().await;
                    return Err(if config.workspace {
                        problem(
                            "workspace_unavailable",
                            "The configured workspace service could not be reached.",
                        )
                    } else {
                        problem(
                            "external_mcp_unavailable",
                            "A configured external tool service could not be reached.",
                        )
                    });
                }
                if toolbox.sessions.len() > index
                    && let Some(session) = toolbox.sessions.pop()
                {
                    session.close().await;
                }
                toolbox.specs.truncate(first_tool);
                toolbox.remote.retain(|_, (server, _)| *server != index);
            }
        }
        if !access.asks() {
            let workspace_configured = self.servers.iter().any(|(server, _)| server.workspace);
            for (scope, message) in [
                (
                    ToolScope::WorkspaceRead,
                    "The connected workspace does not offer file reads.",
                ),
                (
                    ToolScope::WorkspaceWrite,
                    "The connected workspace does not offer file edits.",
                ),
                (
                    ToolScope::WorkspaceShell,
                    "The connected workspace does not offer shell commands.",
                ),
            ] {
                if !access.allows(scope)
                    || toolbox.remote.keys().any(|alias| {
                        alias
                            .strip_prefix("mcp__workspace__")
                            .and_then(workspace_scope)
                            == Some(scope)
                    })
                {
                    continue;
                }
                toolbox.close().await;
                return Err(if workspace_configured {
                    problem("workspace_permission_unavailable", message)
                } else {
                    problem(
                        "workspace_unconfigured",
                        "Connect a workspace on the assistant server before requesting workspace access.",
                    )
                });
            }
            if access.allows(ToolScope::ExternalMcp)
                && !toolbox
                    .remote
                    .keys()
                    .any(|alias| !alias.starts_with("mcp__workspace__"))
            {
                toolbox.close().await;
                return Err(problem(
                    "external_mcp_unconfigured",
                    "No allowlisted external tools are connected to the assistant server.",
                ));
            }
        }
        Ok(toolbox)
    }

    async fn discover_server(
        &self,
        toolbox: &mut Toolbox,
        config: &McpConfig,
        url: &Url,
        access: ToolAccess,
    ) -> Result<(), Problem> {
        let allowed = config
            .tools
            .iter()
            .filter(|name| config.scope(name).is_some_and(|scope| access.allows(scope)))
            .map(String::as_str)
            .collect::<HashSet<_>>();
        if allowed.is_empty() {
            return Ok(());
        }
        let mut session = McpSession {
            http: self.http.clone(),
            url: url.clone(),
            bearer_token: config.bearer_token.clone(),
            session_id: None,
            closing: AtomicBool::new(false),
        };
        let (result, session_id) = session
            .rpc(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL,
                    "capabilities": {},
                    "clientInfo": {"name":"adlamrub","version":env!("CARGO_PKG_VERSION")},
                }),
            )
            .await?;
        session.session_id = session_id;
        let index = toolbox.sessions.len();
        toolbox.sessions.push(session);
        let session = &toolbox.sessions[index];
        if result["protocolVersion"] != PROTOCOL || !result["capabilities"]["tools"].is_object() {
            return Err(mcp_error(
                "MCP server did not negotiate the required tools protocol.",
            ));
        }
        session.initialized().await?;
        let mut seen_cursors = HashSet::new();
        let mut cursor = None;
        for _ in 0..32 {
            let params = cursor
                .take()
                .map_or(json!({}), |cursor| json!({"cursor": cursor}));
            let (result, _) = session.rpc("tools/list", params).await?;
            let tools = result["tools"]
                .as_array()
                .ok_or_else(|| mcp_error("MCP tool discovery returned an invalid catalog."))?;
            for tool in tools {
                let name = tool["name"]
                    .as_str()
                    .ok_or_else(|| mcp_error("MCP tool is missing its name."))?;
                if !allowed.contains(name) {
                    continue;
                }
                if tool["inputSchema"]["type"] != "object"
                    || toolbox.specs.len() >= MAX_REGISTERED_TOOLS
                {
                    return Err(mcp_error(
                        "MCP tool has an invalid input schema or the tool catalog is full.",
                    ));
                }
                let alias = model_name(&config.id, name);
                if toolbox
                    .remote
                    .insert(alias.clone(), (index, name.into()))
                    .is_some()
                {
                    return Err(mcp_error(
                        "MCP discovery returned a duplicate model tool name.",
                    ));
                }
                let spec = if alias == crate::client_file::COMPILE_TOOL {
                    crate::client_file::compile_spec()
                } else {
                    ToolSpec {
                        name: alias,
                        description: tool["description"].as_str().unwrap_or(name).into(),
                        parameters: tool["inputSchema"].clone(),
                    }
                };
                toolbox.specs.push(spec);
            }
            let Some(next) = result.get("nextCursor").filter(|next| !next.is_null()) else {
                break;
            };
            let next = next
                .as_str()
                .ok_or_else(|| mcp_error("MCP returned an invalid catalog cursor."))?;
            if !seen_cursors.insert(next.to_owned()) {
                return Err(mcp_error("MCP repeated a catalog cursor."));
            }
            cursor = Some(next.to_owned());
        }
        if cursor.is_some() {
            return Err(mcp_error("MCP tool catalog exceeded the pagination limit."));
        }
        Ok(())
    }
}

#[async_trait]
impl ToolProvider for McpConnector {
    async fn open(&self, _: Invocation) -> Result<Box<dyn ToolSet>, Problem> {
        Ok(Box::new(self.open_toolbox(ToolAccess::default()).await?))
    }

    async fn open_scoped(
        &self,
        _: Invocation,
        access: ToolAccess,
    ) -> Result<Box<dyn ToolSet>, Problem> {
        Ok(Box::new(self.open_toolbox(access).await?))
    }
}

struct Toolbox {
    specs: Vec<ToolSpec>,
    remote: HashMap<String, (usize, String)>,
    sessions: Vec<McpSession>,
}

#[async_trait]
impl ToolSet for Toolbox {
    async fn close(&self) {
        join_all(self.sessions.iter().map(McpSession::close)).await;
    }

    fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    async fn call(&self, request: ToolRequest<'_>) -> Result<Value, Problem> {
        if request.name == "clock_utc" {
            if !request.arguments.is_empty() {
                return Err(problem(
                    "invalid_tool_arguments",
                    "clock_utc takes an empty object.",
                ));
            }
            return Ok(json!({"utc": Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)}));
        }
        if approvals::required(request.name) {
            return Err(problem(
                "approval_required",
                "This workspace action needs owner approval.",
            ));
        }
        self.remote_call(&request, "tools/call", None).await
    }

    async fn prepare_action(&self, request: &ToolRequest<'_>) -> Result<PreparedAction, Problem> {
        let result = self
            .remote_call(request, "adlamrub/previewAction", None)
            .await?;
        let prepared: PreparedAction = serde_json::from_value(result["structured_content"].clone())
            .map_err(|_| mcp_error("The workspace returned an invalid action preview."))?;
        let valid = prepared.binding.as_ref().is_some_and(|value| {
            value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        if !valid {
            return Err(mcp_error(
                "The workspace returned an invalid action binding.",
            ));
        }
        Ok(prepared)
    }

    async fn call_approved(
        &self,
        request: ToolRequest<'_>,
        binding: Option<String>,
    ) -> Result<Value, Problem> {
        let binding = binding.ok_or_else(|| {
            problem(
                "approval_required",
                "The workspace action binding is missing.",
            )
        })?;
        self.remote_call(&request, "tools/call", Some(binding))
            .await
    }
}

impl Toolbox {
    async fn remote_call(
        &self,
        request: &ToolRequest<'_>,
        method: &str,
        binding: Option<String>,
    ) -> Result<Value, Problem> {
        let (server, name) = self
            .remote
            .get(request.name)
            .ok_or_else(|| problem("unknown_tool", "The requested tool is unavailable."))?;
        let mut params = json!({"name":name,"arguments":request.arguments});
        if let Some(binding) = binding {
            params["approval_binding"] = json!(binding);
        }
        let (result, _) = self.sessions[*server].rpc(method, params).await?;
        if result["isError"].as_bool().unwrap_or(false) {
            let structured = &result["structuredContent"]["error"];
            let detail = match (structured["code"].as_str(), structured["message"].as_str()) {
                (Some(code), Some(message)) => Some(format!("{code}: {message}")),
                _ => result["content"]
                    .as_array()
                    .and_then(|items| {
                        items.iter().find_map(|item| {
                            (item["type"] == "text")
                                .then(|| item["text"].as_str())
                                .flatten()
                        })
                    })
                    .map(str::to_owned),
            };
            let detail: String = detail
                .as_deref()
                .unwrap_or("The MCP tool returned an error.")
                .chars()
                .take(512)
                .collect();
            return Err(problem("mcp_tool_error", &detail));
        }
        let content = result["content"]
            .as_array()
            .ok_or_else(|| mcp_error("MCP tool returned invalid content."))?;
        // The starter gateway consumes text only, including MCP structuredContent.
        let text: Vec<_> = content
            .iter()
            .filter_map(|item| {
                (item["type"] == "text")
                    .then(|| item["text"].as_str())
                    .flatten()
            })
            .collect();
        let omitted = content.len() - text.len();
        Ok(
            json!({"text": text, "structured_content": result.get("structuredContent"), "omitted_content_items": omitted}),
        )
    }
}

struct McpSession {
    http: Client,
    url: Url,
    bearer_token: Option<String>,
    session_id: Option<header::HeaderValue>,
    closing: AtomicBool,
}

impl McpSession {
    fn request(&self, method: reqwest::Method) -> RequestBuilder {
        let mut request = self.http.request(method, self.url.clone());
        if let Some(token) = &self.bearer_token {
            request = request.bearer_auth(token);
        }
        if let Some(session) = &self.session_id {
            request = request.header(SESSION_HEADER, session);
        }
        request.header(header::ACCEPT, "application/json, text/event-stream")
    }

    fn close_request(&self) -> Option<RequestBuilder> {
        self.session_id.as_ref()?;
        if self.closing.swap(true, Ordering::Relaxed) {
            return None;
        }
        Some(
            self.request(reqwest::Method::DELETE)
                .header(VERSION_HEADER, PROTOCOL)
                .timeout(Duration::from_secs(2)),
        )
    }

    async fn close(&self) {
        if let Some(request) = self.close_request() {
            let _ = request.send().await;
        }
    }

    async fn initialized(&self) -> Result<(), Problem> {
        let response = self
            .request(reqwest::Method::POST)
            .header(VERSION_HEADER, PROTOCOL)
            .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .await
            .map_err(|_| mcp_error("MCP initialization notification failed."))?;
        if response.status() != StatusCode::ACCEPTED {
            return Err(mcp_error(
                "MCP server rejected the initialization notification.",
            ));
        }
        Ok(())
    }

    async fn rpc(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(Value, Option<header::HeaderValue>), Problem> {
        let id = Uuid::new_v4().to_string();
        let mut request = self.request(reqwest::Method::POST);
        if method != "initialize" {
            request = request.header(VERSION_HEADER, PROTOCOL);
        }
        let response = request
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .map_err(|_| mcp_error("MCP server could not be reached."))?;
        if !response.status().is_success() {
            return Err(mcp_error("MCP server rejected the request."));
        }
        let session = response.headers().get(SESSION_HEADER).cloned();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim);
        let data = match content_type {
            Some("application/json") => transport::body_json(response, MAX_RESPONSE_BYTES).await,
            Some("text/event-stream") => sse_response(response, &id).await,
            _ => Err(()),
        }
        .map_err(|_| mcp_error("MCP transport returned an invalid response."))?;
        if data["jsonrpc"] != "2.0" || data["id"] != id || data.get("error").is_some() {
            return Err(mcp_error("MCP JSON-RPC call failed."));
        }
        let result = data
            .get("result")
            .filter(|result| result.is_object())
            .cloned()
            .ok_or_else(|| mcp_error("MCP response is missing a result."))?;
        Ok((result, session))
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        // Discovery can be cancelled after negotiation and before a ToolSet is returned.
        if let Ok(runtime) = tokio::runtime::Handle::try_current()
            && let Some(request) = self.close_request()
        {
            runtime.spawn(async move {
                let _ = request.send().await;
            });
        }
    }
}

async fn sse_response(response: Response, id: &str) -> Result<Value, ()> {
    let mut received = 0;
    let events = response
        .bytes_stream()
        .map(|chunk| {
            let chunk = chunk.map_err(|_| ())?;
            received += chunk.len();
            if received > MAX_RESPONSE_BYTES {
                return Err(());
            }
            Ok(chunk)
        })
        .eventsource();
    pin_mut!(events);
    while let Some(event) = events.next().await {
        let event = event.map_err(|_| ())?;
        if event.data.trim().is_empty() {
            continue;
        }
        let data: Value = serde_json::from_str(&event.data).map_err(|_| ())?;
        if data["id"] == id && (data.get("result").is_some() || data.get("error").is_some()) {
            return Ok(data);
        }
    }
    Err(())
}

fn model_name(server: &str, tool: &str) -> String {
    format!("mcp__{server}__{tool}")
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("__")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn mcp_error(message: &str) -> Problem {
    problem("mcp_unavailable", message)
}
