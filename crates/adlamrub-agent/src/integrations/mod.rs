//! Owner-configured tools that use fixed provider endpoints.
mod calendar;
mod cubetouch;
mod feed;
mod light;
mod lookup;

use std::{env, error::Error, future::pending, sync::Arc, time::Duration};

use adlamrub_contracts::{LightState, Problem, ToolAccess, ToolScope};
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use reqwest::{RequestBuilder, Response, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    agent::{Invocation, PreparedAction, ToolProvider, ToolRequest, ToolSet, ToolSpec, problem},
    mcp::McpConnector,
    reminders::Scheduler,
    store::Store,
    transport,
};

type ConfigError = Box<dyn Error + Send + Sync>;
type ToolResult = Result<Value, Problem>;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(9);
const MAX_RESULTS: usize = 10;

pub struct Integrations {
    web: Option<lookup::WebSearch>,
    github: Option<lookup::GitHub>,
    google: Option<calendar::GoogleCalendar>,
    feed: Option<feed::Feed>,
    reminders: Option<Scheduler>,
    cubetouch: Option<cubetouch::CubeTouch>,
    light: Option<light::Light>,
    specs: Vec<ToolSpec>,
}

impl Integrations {
    pub fn from_env(store: Store) -> Result<Self, ConfigError> {
        let client = transport::client()?;
        let cubetouch = cubetouch::CubeTouch::from_env(client.clone())?;
        let light = light::Light::from_env(client.clone())?;
        let web = optional("ADLAMRUB_SEARXNG_URL")?
            .map(|url| lookup::WebSearch::new(client.clone(), base_url(&url, true)?))
            .transpose()?;
        let github = if flag("ADLAMRUB_GITHUB_ENABLED")? {
            Some(lookup::GitHub::new(
                client.clone(),
                configured_base("ADLAMRUB_GITHUB_API_URL", "https://api.github.com")?,
                optional("ADLAMRUB_GITHUB_TOKEN")?,
            ))
        } else {
            None
        };
        let google_config = [
            optional("ADLAMRUB_GOOGLE_CLIENT_ID")?,
            optional("ADLAMRUB_GOOGLE_CLIENT_SECRET")?,
            optional("ADLAMRUB_GOOGLE_REFRESH_TOKEN")?,
        ];
        let google = match google_config {
            [None, None, None] => None,
            [Some(client_id), Some(client_secret), Some(refresh_token)] => {
                Some(calendar::GoogleCalendar::new(
                    client.clone(),
                    calendar::GoogleConfig {
                        token_url: secure_url(
                            &optional("ADLAMRUB_GOOGLE_TOKEN_URL")?
                                .unwrap_or_else(|| "https://oauth2.googleapis.com/token".into()),
                        )?,
                        calendar_api: configured_base(
                            "ADLAMRUB_GOOGLE_CALENDAR_API_URL",
                            "https://www.googleapis.com/calendar/v3",
                        )?,
                        calendar_id: optional("ADLAMRUB_GOOGLE_CALENDAR_ID")?
                            .unwrap_or_else(|| "primary".into()),
                        client_id,
                        client_secret,
                        refresh_token,
                    },
                )?)
            }
            _ => {
                return Err(
                    "configure the Google client ID, client secret and refresh token together"
                        .into(),
                );
            }
        };
        let feed = if let Some(url) = optional("ADLAMRUB_ICAL_FEED_URL")? {
            let zone = optional("ADLAMRUB_ICAL_TIME_ZONE")?.unwrap_or_else(|| "UTC".into());
            Some(feed::Feed::new(
                client.clone(),
                secure_url(&url)?,
                zone.parse()
                    .map_err(|_| "invalid IANA timezone in ADLAMRUB_ICAL_TIME_ZONE")?,
            ))
        } else {
            None
        };
        let reminders = if flag("ADLAMRUB_REMINDERS_ENABLED")? {
            let token = optional("ADLAMRUB_TELEGRAM_BOT_TOKEN")?
                .ok_or("set ADLAMRUB_TELEGRAM_BOT_TOKEN to enable reminders")?;
            let owner = optional("ADLAMRUB_TELEGRAM_OWNER_ID")?
                .ok_or("set ADLAMRUB_TELEGRAM_OWNER_ID to enable reminders")?
                .parse()
                .map_err(|_| "invalid ADLAMRUB_TELEGRAM_OWNER_ID")?;
            Some(Scheduler::new(
                store,
                client,
                configured_base("ADLAMRUB_TELEGRAM_API_ORIGIN", "https://api.telegram.org")?,
                &token,
                owner,
            )?)
        } else {
            None
        };
        let mut integrations = Self {
            web,
            github,
            google,
            feed,
            reminders,
            cubetouch,
            light,
            specs: vec![],
        };
        integrations.specs = integrations.tool_specs();
        Ok(integrations)
    }

    pub async fn run_scheduler(&self) -> Result<(), ConfigError> {
        match &self.reminders {
            Some(scheduler) => scheduler.run().await,
            None => pending().await,
        }
    }

    pub fn cubetouch_enabled(&self) -> bool {
        self.cubetouch.is_some()
    }

    fn tool_specs(&self) -> Vec<ToolSpec> {
        let mut specs = Vec::new();
        if self.cubetouch.is_some() {
            specs.push(spec("cubetouch_press", "Propose one press of the owner's configured CubeTouch (Fingerbot). Use when asked to press or activate CubeTouch. The app prompts the owner for exact approval. A bridge acceptance or device acknowledgement does not verify physical movement.", json!({}), &[]));
        }
        if self.light.is_some() {
            specs.push(spec(
                "light_set",
                "Propose turning the owner's configured Home Assistant light on or off, including when they say 'turn the lights on' or 'turn the lights off'. Requires one exact owner approval.",
                json!({"state": {"type": "string", "enum": ["on", "off"]}}),
                &["state"],
            ));
        }
        if self.web.is_some() {
            specs.push(spec(
                "web_search",
                "Search the web via SearXNG and return result links and snippets.",
                json!({"query":text_input(400), "limit":limit_input()}),
                &["query"],
            ));
        }
        if self.reminders.is_some() {
            specs.push(spec(
                "reminder_schedule", "Schedule a one-time Telegram reminder for the owner. Use a future RFC 3339 time with its timezone offset.",
                json!({"due_at":text_input(40), "message":text_input(1000)}), &["due_at", "message"],
            ));
        }
        let window_properties =
            json!({"start":text_input(40), "end":text_input(40), "limit":limit_input()});
        if self.google.is_some() {
            specs.push(spec(
                "personal_calendar_events",
                "List events on the owner's Google Calendar in an RFC 3339 start and end window.",
                window_properties.clone(),
                &["start", "end"],
            ));
        }
        if self.feed.is_some() {
            specs.push(spec(
                "external_calendar_events", "List occurrences from the configured external calendar in an RFC 3339 start and end window.",
                window_properties, &["start", "end"],
            ));
        }
        if self.github.is_some() {
            let repo_properties = json!({"owner":text_input(100), "repo":text_input(100)});
            specs.push(spec(
                "github_repository",
                "Look up a GitHub repository by its owner and name.",
                repo_properties.clone(),
                &["owner", "repo"],
            ));
            let mut issue_properties = repo_properties;
            issue_properties["number"] = json!({"type":"integer","minimum":1,"maximum":2147483647});
            specs.push(spec(
                "github_issue",
                "Look up a GitHub issue by repository owner, name and issue number.",
                issue_properties,
                &["owner", "repo", "number"],
            ));
        }
        specs
    }

    async fn call(&self, request: ToolRequest<'_>) -> ToolResult {
        let args = Value::Object(request.arguments);
        match request.name {
            "cubetouch_press" => enabled(&self.cubetouch)?.press().await,
            "light_set" => {
                let LightArgs { state } = parse(args)?;
                enabled(&self.light)?.set(state).await
            }
            "web_search" => {
                let SearchArgs { query, limit } = parse(args)?;
                enabled(&self.web)?.search(&query, limit).await
            }
            "reminder_schedule" => {
                let ReminderArgs { due_at, message } = parse(args)?;
                enabled(&self.reminders)?
                    .schedule(request.invocation.run_id, timestamp(&due_at)?, message)
                    .await
            }
            "personal_calendar_events" => {
                enabled(&self.google)?
                    .events(CalendarWindow::parse(args)?)
                    .await
            }
            "external_calendar_events" => {
                enabled(&self.feed)?
                    .events(CalendarWindow::parse(args)?)
                    .await
            }
            "github_repository" => {
                let RepoArgs { owner, repo } = parse(args)?;
                enabled(&self.github)?.repository(&owner, &repo).await
            }
            "github_issue" => {
                let IssueArgs {
                    owner,
                    repo,
                    number,
                } = parse(args)?;
                enabled(&self.github)?.issue(&owner, &repo, number).await
            }
            _ => Err(problem(
                "unknown_tool",
                "This integration tool is unavailable.",
            )),
        }
    }
}

pub struct IntegratedTools {
    mcp: McpConnector,
    integrations: Arc<Integrations>,
}

impl IntegratedTools {
    pub fn new(mcp: McpConnector, integrations: Arc<Integrations>) -> Self {
        Self { mcp, integrations }
    }
}

struct RunTools {
    specs: Vec<ToolSpec>,
    integration_tools: Vec<ToolSpec>,
    mcp: Box<dyn ToolSet>,
    integrations: Arc<Integrations>,
}

const INTEGRATION_SCOPES: [(ToolScope, &str, &str); 7] = [
    (
        ToolScope::WebSearch,
        "web_search_unconfigured",
        "The assistant server has no web search provider configured.",
    ),
    (
        ToolScope::Reminder,
        "reminder_unconfigured",
        "The assistant server has no Telegram reminder delivery configured.",
    ),
    (
        ToolScope::CalendarRead,
        "calendar_unconfigured",
        "The assistant server has no calendar configured.",
    ),
    (
        ToolScope::GithubRead,
        "github_unconfigured",
        "The assistant server has no GitHub integration configured.",
    ),
    (
        ToolScope::CubeTouch,
        "cubetouch_unconfigured",
        "The assistant server has no CubeTouch bridge configured.",
    ),
    (
        ToolScope::Lights,
        "lights_unconfigured",
        "The assistant server has no light configured.",
    ),
    (
        ToolScope::LocalBle,
        "ble_devices_unconfigured",
        "Local Bluetooth tools need a configured native companion.",
    ),
];

fn integration_scope(name: &str) -> Option<ToolScope> {
    Some(match name {
        "web_search" => ToolScope::WebSearch,
        "reminder_schedule" => ToolScope::Reminder,
        "cubetouch_press" => ToolScope::CubeTouch,
        "light_set" => ToolScope::Lights,
        "personal_calendar_events" | "external_calendar_events" => ToolScope::CalendarRead,
        "github_repository" | "github_issue" => ToolScope::GithubRead,
        _ => return None,
    })
}

#[async_trait]
impl ToolProvider for IntegratedTools {
    async fn open(&self, invocation: Invocation) -> Result<Box<dyn ToolSet>, Problem> {
        self.open_scoped(invocation, ToolAccess::default()).await
    }

    async fn open_scoped(
        &self,
        invocation: Invocation,
        access: ToolAccess,
    ) -> Result<Box<dyn ToolSet>, Problem> {
        let integration_tools = self
            .integrations
            .specs
            .iter()
            .filter(|spec| integration_scope(&spec.name).is_some_and(|scope| access.allows(scope)))
            .cloned()
            .collect::<Vec<_>>();
        if !access.asks() {
            for (scope, code, message) in INTEGRATION_SCOPES {
                if access.allows(scope)
                    && !integration_tools
                        .iter()
                        .any(|spec| integration_scope(&spec.name) == Some(scope))
                {
                    return Err(problem(code, message));
                }
            }
        }
        let mcp = self.mcp.open_scoped(invocation, access).await?;
        if integration_tools.is_empty() {
            return Ok(mcp);
        }
        let mut specs = mcp.specs().to_vec();
        specs.extend_from_slice(&integration_tools);
        Ok(Box::new(RunTools {
            specs,
            integration_tools,
            mcp,
            integrations: self.integrations.clone(),
        }))
    }
}

#[async_trait]
impl ToolSet for RunTools {
    fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    async fn call(&self, request: ToolRequest<'_>) -> ToolResult {
        if matches!(
            request.name,
            "reminder_schedule" | "cubetouch_press" | "light_set"
        ) {
            return Err(problem(
                "approval_required",
                "This action needs owner approval.",
            ));
        }
        if self
            .integration_tools
            .iter()
            .any(|spec| spec.name == request.name)
        {
            self.integrations.call(request).await
        } else {
            self.mcp.call(request).await
        }
    }

    async fn prepare_action(&self, request: &ToolRequest<'_>) -> Result<PreparedAction, Problem> {
        if request.name == "cubetouch_press" {
            return Ok(PreparedAction {
                action: enabled(&self.integrations.cubetouch)?.preview(),
                binding: None,
            });
        }
        if request.name == "light_set" {
            let LightArgs { state } = parse(Value::Object(request.arguments.clone()))?;
            return Ok(PreparedAction {
                action: enabled(&self.integrations.light)?.preview(state),
                binding: None,
            });
        }
        if request.name != "reminder_schedule" {
            return self.mcp.prepare_action(request).await;
        }
        let ReminderArgs { due_at, message } = parse(Value::Object(request.arguments.clone()))?;
        let action =
            enabled(&self.integrations.reminders)?.preview(timestamp(&due_at)?, &message)?;
        Ok(PreparedAction {
            action,
            binding: None,
        })
    }

    async fn call_approved(&self, request: ToolRequest<'_>, binding: Option<String>) -> ToolResult {
        if matches!(
            request.name,
            "reminder_schedule" | "cubetouch_press" | "light_set"
        ) {
            self.integrations.call(request).await
        } else {
            self.mcp.call_approved(request, binding).await
        }
    }

    async fn close(&self) {
        self.mcp.close().await;
    }
}

#[derive(Deserialize)]
struct LightArgs {
    state: LightState,
}

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Deserialize)]
struct ReminderArgs {
    due_at: String,
    message: String,
}

#[derive(Deserialize)]
struct RepoArgs {
    owner: String,
    repo: String,
}

#[derive(Deserialize)]
struct IssueArgs {
    owner: String,
    repo: String,
    number: u32,
}

#[derive(Deserialize)]
struct WindowArgs {
    start: String,
    end: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Clone, Copy)]
struct CalendarWindow {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    limit: usize,
}

impl CalendarWindow {
    fn parse(args: Value) -> Result<Self, Problem> {
        let WindowArgs { start, end, limit } = parse(args)?;
        let (start, end) = (timestamp(&start)?, timestamp(&end)?);
        if end <= start || end - start > TimeDelta::days(90) {
            return Err(problem(
                "invalid_calendar_window",
                "Use a start and end window of at most 90 days.",
            ));
        }
        Ok(Self { start, end, limit })
    }
}

fn enabled<T>(service: &Option<T>) -> Result<&T, Problem> {
    service
        .as_ref()
        .ok_or_else(|| problem("unknown_tool", "This integration tool is unavailable."))
}

fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, Problem> {
    serde_json::from_value(args).map_err(|_| {
        problem(
            "invalid_tool_arguments",
            "The integration received invalid arguments.",
        )
    })
}

fn timestamp(input: &str) -> Result<DateTime<Utc>, Problem> {
    DateTime::parse_from_rfc3339(input)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|_| {
            problem(
                "invalid_tool_arguments",
                "Use an RFC 3339 timestamp with a timezone offset.",
            )
        })
}

fn default_limit() -> usize {
    5
}

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        parameters: json!({"type":"object", "properties":properties, "required":required, "additionalProperties":false}),
    }
}

fn text_input(max: usize) -> Value {
    json!({"type":"string","minLength":1,"maxLength":max})
}

fn limit_input() -> Value {
    json!({"type":"integer","minimum":1,"maximum":MAX_RESULTS})
}

fn optional(key: &str) -> Result<Option<String>, ConfigError> {
    match adlamrub_contracts::config_var(key) {
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn flag(key: &str) -> Result<bool, ConfigError> {
    match optional(key)?.as_deref() {
        Some("true" | "1") => Ok(true),
        Some("false" | "0") | None => Ok(false),
        _ => Err(format!("{key} must be true or false").into()),
    }
}

fn secure_url(input: &str) -> Result<Url, &'static str> {
    let url = transport::endpoint(input)?;
    let local = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if url.scheme() != "https" && !local {
        return Err("integration endpoints require HTTPS or a loopback fixture");
    }
    Ok(url)
}

fn configured_base(key: &str, default: &str) -> Result<Url, ConfigError> {
    Ok(base_url(
        &optional(key)?.unwrap_or_else(|| default.into()),
        false,
    )?)
}

fn base_url(input: &str, allow_private_http: bool) -> Result<Url, &'static str> {
    let mut url = if allow_private_http {
        transport::endpoint(input)?
    } else {
        secure_url(input)?
    };
    if url.query().is_some() {
        return Err("integration base URLs cannot contain a query");
    }
    let mut path = url
        .path_segments_mut()
        .map_err(|_| "invalid integration base URL")?;
    path.pop_if_empty().push("");
    drop(path);
    Ok(url)
}

async fn request(builder: RequestBuilder) -> Result<Response, Problem> {
    builder.timeout(REQUEST_TIMEOUT).send().await.map_err(|_| {
        problem(
            "integration_unavailable",
            "The integration provider could not be reached.",
        )
    })
}

async fn json_response(response: Response) -> ToolResult {
    if !response.status().is_success() {
        return Err(http_problem(response.status()));
    }
    transport::body_json(response, 512 * 1024)
        .await
        .map_err(|_| invalid_response())
}

fn http_problem(status: StatusCode) -> Problem {
    match status {
        StatusCode::TOO_MANY_REQUESTS => rate_limited(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            problem("integration_access_denied", "The provider denied access.")
        }
        StatusCode::NOT_FOUND => problem(
            "integration_not_found",
            "The provider could not find the requested resource.",
        ),
        _ if status.is_server_error() => problem(
            "integration_unavailable",
            "The integration provider is unavailable.",
        ),
        _ => problem(
            "integration_rejected",
            "The integration provider rejected the request.",
        ),
    }
}

fn rate_limited() -> Problem {
    problem(
        "integration_rate_limited",
        "The provider's rate limit was reached. Try again later.",
    )
}

fn invalid_response() -> Problem {
    problem(
        "integration_invalid_response",
        "The provider returned an invalid or oversized response.",
    )
}

fn clipped(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn field(data: &Value, name: &str, bytes: usize) -> Option<String> {
    data[name]
        .as_str()
        .map(|text| clipped(text, bytes).to_owned())
}
