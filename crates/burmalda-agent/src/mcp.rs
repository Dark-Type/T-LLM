use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use async_trait::async_trait;
use burmalda_contracts::Problem;
use chrono::{SecondsFormat, Utc};
use eventsource_stream::Eventsource;
use futures_util::{StreamExt, pin_mut};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url, header};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    agent::{Invocation, ToolProvider, ToolRequest, ToolSet, ToolSpec, problem},
    transport,
};

const PROTOCOL: &str = "2025-11-25";
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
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

    async fn open_toolbox(&self) -> Result<Toolbox, Problem> {
        let mut toolbox = Toolbox {
            specs: vec![ToolSpec {
                name: "clock_utc".into(),
                description: "Read the current UTC date and time.".into(),
                parameters: json!({"type":"object","properties":{},"additionalProperties":false}),
            }],
            remote: HashMap::new(),
            sessions: Vec::new(),
        };
        if let Err(error) = self.discover(&mut toolbox).await {
            toolbox.close().await;
            return Err(error);
        }
        Ok(toolbox)
    }

    async fn discover(&self, toolbox: &mut Toolbox) -> Result<(), Problem> {
        for (config, url) in &self.servers {
            let mut session = McpSession {
                http: self.http.clone(),
                url: url.clone(),
                bearer_token: config.bearer_token.clone(),
                session_id: None,
            };
            let (result, session_id) = session
                .rpc(
                    "initialize",
                    json!({
                        "protocolVersion": PROTOCOL,
                        "capabilities": {},
                        "clientInfo": {"name":"burmalda","version":env!("CARGO_PKG_VERSION")},
                    }),
                )
                .await?;
            session.session_id = session_id;
            let index = toolbox.sessions.len();
            toolbox.sessions.push(session);
            let session = &toolbox.sessions[index];
            if result["protocolVersion"] != PROTOCOL || !result["capabilities"]["tools"].is_object()
            {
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
                    if !config.tools.iter().any(|allowed| allowed == name) {
                        continue;
                    }
                    if tool["inputSchema"]["type"] != "object" || toolbox.specs.len() >= 64 {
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
                    toolbox.specs.push(ToolSpec {
                        name: alias,
                        description: tool["description"].as_str().unwrap_or(name).into(),
                        parameters: tool["inputSchema"].clone(),
                    });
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
        }
        Ok(())
    }
}

#[async_trait]
impl ToolProvider for McpConnector {
    async fn open(&self, _: Invocation) -> Result<Box<dyn ToolSet>, Problem> {
        Ok(Box::new(self.open_toolbox().await?))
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
        for session in &self.sessions {
            if session.session_id.is_some() {
                let _ = session
                    .request(reqwest::Method::DELETE)
                    .header(VERSION_HEADER, PROTOCOL)
                    .timeout(Duration::from_secs(2))
                    .send()
                    .await;
            }
        }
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
        let (server, name) = self
            .remote
            .get(request.name)
            .ok_or_else(|| problem("unknown_tool", "The requested tool is unavailable."))?;
        let (result, _) = self.sessions[*server]
            .rpc(
                "tools/call",
                json!({
                    "name": name, "arguments": request.arguments,
                }),
            )
            .await?;
        if result["isError"].as_bool().unwrap_or(false) {
            return Err(problem("mcp_tool_error", "The MCP tool returned an error."));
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
