use std::{
    collections::HashMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use adlamrub_client::{Api, ApiError};
use adlamrub_contracts::{ApprovalStatus, Channel, Run, ToolAccess, ToolScope};
use reqwest::{Client, Url, redirect};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;

type Error = Box<dyn std::error::Error + Send + Sync>;

const HELP: &str = "adlamrub\n/sessions · list sessions\n/new <title> · create a session\n/session <id> · select a session\n/history · recent turns\n/watch [run ID] · resume polling\n/status [run ID] · check a run\n/cancel [run ID] · request cancellation\n/task <scopes> <message> · allow reminder, web-search, calendar-read, or github-read for one run\nSend a message to submit a turn in the selected session.";

#[derive(Default, Deserialize, Serialize)]
struct State {
    offset: Option<i64>,
    session: Option<Uuid>,
    watching: Vec<Uuid>,
    #[serde(default)]
    notified_approvals: HashMap<Uuid, Uuid>,
}

impl State {
    fn load(path: &Path) -> Result<Self, Error> {
        match fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn save(&self, path: &Path) -> Result<(), Error> {
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut file, self)?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    fn watch(&mut self, id: Uuid) {
        if !self.watching.contains(&id) {
            self.watching.push(id);
        }
    }
}

struct Bot {
    client: Client,
    endpoint: Url,
    id: String,
    owner: i64,
}

#[derive(Deserialize)]
struct TelegramResponse<T> {
    ok: bool,
    result: Option<T>,
}

#[derive(Deserialize)]
struct Update {
    update_id: i64,
    message: Option<Incoming>,
}

#[derive(Deserialize)]
struct Incoming {
    chat: Chat,
    from: Option<User>,
    text: Option<String>,
    forward_origin: Option<Value>,
    via_bot: Option<Value>,
}

#[derive(Deserialize)]
struct Chat {
    id: i64,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct User {
    id: i64,
}

impl Bot {
    fn connect(origin: &str, token: &str, owner: i64) -> Result<Self, Error> {
        let (id, secret) = token.split_once(':').ok_or("Invalid Telegram bot token.")?;
        if id.is_empty()
            || !id.bytes().all(|byte| byte.is_ascii_digit())
            || secret.is_empty()
            || !secret
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err("Invalid Telegram bot token.".into());
        }
        let origin = Url::parse(origin).map_err(|_| "Invalid Telegram API origin.")?;
        if (origin.scheme() != "https"
            && !(origin.scheme() == "http" && origin.host_str() == Some("127.0.0.1")))
            || origin.query().is_some()
            || origin.fragment().is_some()
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.path() != "/"
        {
            return Err("Use an HTTPS Telegram API origin or a loopback fixture.".into());
        }
        Ok(Self {
            client: Client::builder()
                .redirect(redirect::Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(35))
                .build()?,
            endpoint: origin
                .join(&format!("./bot{token}/"))
                .map_err(|_| "Invalid Telegram bot endpoint.")?,
            id: id.to_owned(),
            owner,
        })
    }

    async fn updates(&self, offset: Option<i64>, watching: bool) -> Result<Vec<Update>, Error> {
        self.call("getUpdates", json!({"offset":offset.unwrap_or(0), "timeout":if watching { 2 } else { 25 }, "allowed_updates":["message"]})).await
    }

    async fn send(&self, text: &str) -> Result<(), Error> {
        let _: Value = self
            .call(
                "sendMessage",
                json!({"chat_id": self.owner, "text": bounded_message(text),
                    "link_preview_options": {"is_disabled": true}}),
            )
            .await?;
        Ok(())
    }

    async fn call<T: DeserializeOwned>(&self, method: &str, body: Value) -> Result<T, Error> {
        let endpoint = self
            .endpoint
            .join(method)
            .map_err(|_| "Invalid Telegram API method.")?;
        let response = self
            .client
            .post(endpoint)
            .json(&body)
            .send()
            .await
            .map_err(|_| "Telegram could not be reached.")?;
        if !response.status().is_success() {
            return Err(format!("Telegram returned HTTP {}.", response.status().as_u16()).into());
        }
        let response: TelegramResponse<T> = response
            .json()
            .await
            .map_err(|_| "Telegram returned an unreadable response.")?;
        response
            .result
            .filter(|_| response.ok)
            .ok_or_else(|| "Telegram declined the request.".into())
    }

    fn owner_text<'a>(&self, update: &'a Update) -> Option<(&'a str, bool)> {
        let message = update.message.as_ref()?;
        if message.chat.kind == "private"
            && message.chat.id == self.owner
            && message.from.as_ref()?.id == self.owner
        {
            message
                .text
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(|text| {
                    (
                        text,
                        message.forward_origin.is_none() && message.via_bot.is_none(),
                    )
                })
        } else {
            None
        }
    }
}

fn bounded_message(text: &str) -> String {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > 4_000 {
            return format!("{}\n… See full output in session history.", &text[..index]);
        }
    }
    text.to_owned()
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let bot = Bot::connect(
        &env::var("ADLAMRUB_TELEGRAM_API_ORIGIN")
            .unwrap_or_else(|_| "https://api.telegram.org".into()),
        &env::var("ADLAMRUB_TELEGRAM_BOT_TOKEN").map_err(|_| "Set ADLAMRUB_TELEGRAM_BOT_TOKEN.")?,
        env::var("ADLAMRUB_TELEGRAM_OWNER_ID")
            .map_err(|_| "Set ADLAMRUB_TELEGRAM_OWNER_ID.")?
            .parse()?,
    )?;
    if bot.owner <= 0 {
        return Err("Configure the positive Telegram user ID of the owner.".into());
    }
    let api = Api::connect(
        &env::var("ADLAMRUB_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
        &env::var("ADLAMRUB_API_TOKEN").map_err(|_| "Set ADLAMRUB_API_TOKEN.")?,
        env::var("ADLAMRUB_ALLOW_PRIVATE_HTTP").is_ok_and(|value| value == "true"),
    )?;
    let path = PathBuf::from(
        env::var_os("ADLAMRUB_TELEGRAM_STATE").unwrap_or_else(|| "telegram-state.json".into()),
    );
    let mut state = State::load(&path)?;
    eprintln!("adlamrub · Telegram bot listening");
    loop {
        let result = tokio::select! {
            result = poll(&bot, &api, &mut state, &path) => result,
            _ = tokio::signal::ctrl_c() => return Ok(()),
        };
        if let Err(error) = result {
            eprintln!("adlamrub · {error}");
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

async fn poll(bot: &Bot, api: &Api, state: &mut State, path: &Path) -> Result<(), Error> {
    let updates = bot
        .updates(state.offset, !state.watching.is_empty())
        .await?;
    for update in updates {
        if let Some((text, direct)) = bot.owner_text(&update) {
            let key = format!("telegram:{}:{}", bot.id, update.update_id);
            let reply = match handle(api, state, text, &key, direct).await {
                Ok(reply) => reply,
                Err(error) if error.retryable => return Err(error.into()),
                Err(error) => format!("adlamrub · {error}"),
            };
            bot.send(&reply).await?;
        }
        state.offset = Some(update.update_id + 1);
        state.save(path)?;
    }
    for id in state.watching.clone() {
        match api.run(id).await {
            Ok(run) if run.status.is_terminal() => {
                bot.send(&describe(&run)).await?;
                state.watching.retain(|watched| *watched != id);
                state.notified_approvals.remove(&id);
                state.save(path)?;
            }
            Ok(run) if run.status == adlamrub_contracts::RunStatus::Running => {
                if let Ok(approvals) = api.approvals(id).await
                    && let Some(review) = approvals
                        .iter()
                        .find(|item| item.status == ApprovalStatus::Pending)
                    && state.notified_approvals.get(&id) != Some(&review.id)
                {
                    bot.send(&format!(
                        "Adlamrub requested approval. Open this conversation in the desktop app to review it.\nRun {id}\nSession {}",
                        run.session_id,
                    )).await?;
                    state.notified_approvals.insert(id, review.id);
                    state.save(path)?;
                }
            }
            Err(error) if !error.retryable => {
                bot.send(&format!("adlamrub · Run {id}\n{error}")).await?;
                state.watching.retain(|watched| *watched != id);
                state.notified_approvals.remove(&id);
                state.save(path)?;
            }
            _ => {}
        }
    }
    Ok(())
}

async fn handle(
    api: &Api,
    state: &mut State,
    text: &str,
    key: &str,
    direct: bool,
) -> Result<String, ApiError> {
    let (command, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let command = command.split('@').next().unwrap_or(command);
    let args = args.trim();
    if !direct || !text.starts_with('/') || command == "/task" {
        let (input, access) = if direct && command == "/task" {
            let (scopes, input) = args.split_once(char::is_whitespace).ok_or_else(|| {
                ApiError::new("Use /task <comma-separated scopes> <message>.", false)
            })?;
            let access = scopes
                .parse::<ToolAccess>()
                .map_err(|error| ApiError::new(error.to_string(), false))?;
            if [
                ToolScope::WorkspaceRead,
                ToolScope::WorkspaceWrite,
                ToolScope::WorkspaceShell,
                ToolScope::ExternalMcp,
            ]
            .into_iter()
            .any(|scope| access.allows(scope))
            {
                return Err(ApiError::new(
                    "Use the CLI or GUI to grant workspace or external MCP access.",
                    false,
                ));
            }
            (input.trim(), access)
        } else {
            (
                text,
                if direct {
                    ToolAccess::ask()
                } else {
                    ToolAccess::default()
                },
            )
        };
        let run = api
            .submit_with_access(
                selected(state)?,
                input.into(),
                Channel::Telegram,
                key,
                access,
            )
            .await?;
        if !run.status.is_terminal() {
            state.watch(run.id);
        }
        let mut reply = describe(&run);
        if !run.status.is_terminal() {
            if access.asks() {
                reply.push_str(
                    "\nReview any access request for this conversation in the Adlamrub app.",
                );
            } else if access.allows(ToolScope::Reminder) {
                reply.push_str(
                    "\nReview the exact reminder in the CLI or GUI before it can be scheduled.",
                );
            }
        }
        return Ok(reply);
    }

    match command {
        "/start" | "/help" => Ok(HELP.into()),
        "/sessions" => {
            let mut result = String::from("adlamrub · sessions");
            let sessions = api.sessions().await?;
            for session in sessions.iter().rev().take(15) {
                result.push_str(&format!("\n{}\n/session {}", session.title, session.id));
            }
            if sessions.is_empty() {
                result.push_str("\nUse /new <title> to create a session.");
            }
            Ok(result)
        }
        "/new" => {
            let title = if args.is_empty() { "Telegram" } else { args };
            let session = api.create_session(title.into(), key).await?;
            state.session = Some(session.id);
            Ok(format!(
                "adlamrub · {}\nSession {}",
                session.title, session.id
            ))
        }
        "/session" => {
            let id = if args.is_empty() {
                selected(state)?
            } else {
                parse_id(args)?
            };
            let session = api.session(id).await?;
            state.session = Some(session.id);
            Ok(format!(
                "adlamrub · {}\nSession {}",
                session.title, session.id
            ))
        }
        "/history" => {
            let runs = api.history(selected(state)?).await?;
            let mut result = String::from("adlamrub · history");
            for run in runs.iter().rev().take(5) {
                result.push_str(&format!("\n\n{}\n{}", run.input, describe(run)));
            }
            Ok(result)
        }
        "/status" | "/watch" | "/cancel" => {
            let id = if args.is_empty() {
                api.history(selected(state)?)
                    .await?
                    .last()
                    .map(|run| run.id)
                    .ok_or_else(|| ApiError::new("This session has no runs.", false))?
            } else {
                parse_id(args)?
            };
            let run = if command == "/cancel" {
                api.cancel(id).await?
            } else {
                api.run(id).await?
            };
            if command == "/watch" && !run.status.is_terminal() {
                state.watch(id);
            }
            Ok(describe(&run))
        }
        _ => Ok(HELP.into()),
    }
}

fn selected(state: &State) -> Result<Uuid, ApiError> {
    state.session.ok_or_else(|| {
        ApiError::new(
            "Select a session with /sessions and /session, or create one with /new.",
            false,
        )
    })
}

fn parse_id(text: &str) -> Result<Uuid, ApiError> {
    text.parse()
        .map_err(|_| ApiError::new("Enter a session or run UUID.", false))
}

fn describe(run: &Run) -> String {
    let mut text = format!(
        "adlamrub · {}\nRun {}\nSession {}",
        run.status.as_str(),
        run.id,
        run.session_id
    );
    if let Some(output) = &run.output {
        text.push_str(&format!("\n\n{output}"));
    }
    if let Some(error) = &run.error {
        text.push_str(&format!("\n\n{}", error.message));
    }
    text
}
