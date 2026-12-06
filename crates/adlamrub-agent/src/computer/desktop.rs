use std::{env, io, path::Path, process::Stdio, sync::Arc, time::Duration};

use adlamrub_contracts::{
    ControlObservation, ControlProposal, ControlSession, ControlTarget, Problem,
};
use async_trait::async_trait;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
    time::timeout,
};
use uuid::Uuid;

use super::{
    ComputerAdapter, DeviceSession, DeviceView, ExecutionPermit, closed, frame::response_limit,
};
use crate::agent::problem;

const MAX_LINE: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(3);
const DESKTOP_ENV: &[&str] = &[
    "PATH",
    "SystemRoot",
    "WINDIR",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMFILES",
    "TEMP",
    "TMP",
    "HOME",
    "LANG",
    "LC_ALL",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "XDG_DATA_DIRS",
    "WAYLAND_DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
    "AT_SPI_BUS_ADDRESS",
];

#[derive(Clone)]
pub struct DesktopAdapter(Arc<Mutex<Option<Process>>>);

struct Process {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl DesktopAdapter {
    pub fn start(command: &[String]) -> io::Result<Self> {
        let Some((program, arguments)) = command.split_first() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "A companion executable is required",
            ));
        };
        if !Path::new(program).is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Use the absolute companion executable path",
            ));
        }
        let mut child = Command::new(program)
            .args(arguments)
            .env_clear()
            .envs(
                DESKTOP_ENV
                    .iter()
                    .filter_map(|key| env::var_os(key).map(|value| (key, value))),
            )
            .env("ADLAMRUB_AGENT_PID", std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take().expect("piped input");
        let output = BufReader::new(child.stdout.take().expect("piped output"));
        Ok(Self(Arc::new(Mutex::new(Some(Process {
            _child: child,
            input,
            output,
        })))))
    }

    async fn request<T: for<'a> Deserialize<'a>>(&self, request: Value) -> Result<T, Problem> {
        let response_limit = response_limit(&request, MAX_LINE);
        let mut request = serde_json::to_vec(&request).map_err(|_| unavailable())?;
        request.push(b'\n');
        if request.len() > MAX_LINE {
            return Err(unavailable());
        }
        let mut slot = self.0.lock().await;
        // Cancellation after dispatch drops the process before the pipe can be used again.
        let mut process = slot.take().ok_or_else(unavailable)?;
        let result = timeout(TIMEOUT, async {
            process.input.write_all(&request).await?;
            process.input.flush().await?;
            let mut line = Vec::new();
            (&mut process.output)
                .take(response_limit as u64)
                .read_until(b'\n', &mut line)
                .await?;
            if line.last() != Some(&b'\n') {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Invalid companion frame",
                ));
            }
            Ok(line)
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
        let reply = serde_json::from_slice::<Reply<T>>(&result).map_err(|_| unavailable())?;
        *slot = Some(process);
        match reply {
            Reply::Success { value } => Ok(value),
            Reply::Failure { error } => Err(error),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Reply<T> {
    Success { value: T },
    Failure { error: Problem },
}

#[async_trait]
impl ComputerAdapter for DesktopAdapter {
    async fn targets(&self) -> Vec<ControlTarget> {
        self.request(json!({"op":"targets"}))
            .await
            .unwrap_or_default()
    }

    async fn open(&self, session: &ControlSession) -> Result<Box<dyn DeviceSession>, Problem> {
        self.request::<()>(json!({"op":"open", "session":session}))
            .await?;
        Ok(Box::new(DesktopSession {
            adapter: self.clone(),
            id: session.id,
        }))
    }
}

struct DesktopSession {
    adapter: DesktopAdapter,
    id: Uuid,
}

#[async_trait]
impl DeviceSession for DesktopSession {
    async fn observe(&mut self) -> Result<ControlObservation, Problem> {
        self.adapter
            .request(json!({"op":"observe", "control_id":self.id}))
            .await
    }

    async fn observe_with_frame(&mut self) -> Result<DeviceView, Problem> {
        self.adapter
            .request(json!({"op":"observe", "control_id":self.id, "include_screenshot":true}))
            .await
    }

    async fn execute(
        &mut self,
        proposal: &ControlProposal,
        permit: &ExecutionPermit<'_>,
    ) -> Result<(), Problem> {
        permit.check()?;
        let expires_at_ms = Utc::now().timestamp_millis() + permit.remaining().as_millis() as i64;
        tokio::select! {
            biased;
            _ = permit.revoked() => {
                permit.check()?;
                Err(closed())
            }
            result = self.adapter.request(json!({
                "op":"execute", "control_id":self.id, "proposal":proposal, "expires_at_ms":expires_at_ms
            })) => result,
        }
    }

    async fn stop(&mut self) {
        let _: Result<(), _> = self
            .adapter
            .request(json!({"op":"stop", "control_id":self.id}))
            .await;
    }
}

fn unavailable() -> Problem {
    problem(
        "control_device_unavailable",
        "The desktop companion is unavailable or the input result is uncertain.",
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_during_a_request_closes_the_companion_pipe() {
        let script = r#"
            IFS= read -r request || exit 1
            test "$request" = '{"op":"targets"}' || exit 1
            printf '%s\n' '{"value":[]}'
            IFS= read -r request || exit 1
            IFS= read -r finish || exit 0
        "#;
        let adapter =
            DesktopAdapter::start(&["/bin/sh".into(), "-c".into(), script.into()]).unwrap();
        let targets: Vec<ControlTarget> = adapter.request(json!({"op":"targets"})).await.unwrap();
        assert!(targets.is_empty());
        let response = timeout(
            Duration::from_millis(150),
            adapter.request::<()>(json!({"op":"execute"})),
        )
        .await;
        assert!(response.is_err());
        assert!(adapter.0.lock().await.is_none());
    }
}
