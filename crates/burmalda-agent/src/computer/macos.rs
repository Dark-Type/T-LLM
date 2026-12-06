use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::PathBuf,
    time::Duration,
};

use async_trait::async_trait;
use burmalda_contracts::{
    ControlObservation, ControlProposal, ControlSession, ControlTarget, Problem,
};
use chrono::Utc;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    time::timeout,
};

use super::{
    ComputerAdapter, DeviceSession, DeviceView, ExecutionPermit, closed, frame::response_limit,
};
use crate::agent::problem;

const MESSAGE_LIMIT: usize = 8192;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
type Connection = BufReader<UnixStream>;

pub struct MacAdapter {
    socket: PathBuf,
}

impl MacAdapter {
    pub fn new(socket: impl Into<PathBuf>) -> io::Result<Self> {
        let socket = socket.into();
        if !socket.is_absolute() || socket.as_os_str().len() >= 104 || socket.file_name().is_none()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Use a short absolute path for the macOS control socket.",
            ));
        }
        Ok(Self { socket })
    }

    async fn connect(&self) -> Result<Connection, Problem> {
        let parent = fs::symlink_metadata(self.socket.parent().expect("absolute socket"))
            .map_err(|_| unavailable())?;
        let socket = fs::symlink_metadata(&self.socket).map_err(|_| unavailable())?;
        if !parent.is_dir()
            || !socket.file_type().is_socket()
            || parent.mode() & 0o077 != 0
            || socket.mode() & 0o077 != 0
            || socket.uid() != parent.uid()
        {
            return Err(unavailable());
        }
        let stream = timeout(REQUEST_TIMEOUT, UnixStream::connect(&self.socket))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?;
        if stream.peer_cred().map_err(|_| unavailable())?.uid() != parent.uid() {
            return Err(unavailable());
        }
        Ok(BufReader::new(stream))
    }
}

#[async_trait]
impl ComputerAdapter for MacAdapter {
    async fn targets(&self) -> Vec<ControlTarget> {
        let Ok(mut connection) = self.connect().await else {
            return vec![];
        };
        exchange(&mut connection, json!({"op": "targets"}))
            .await
            .unwrap_or_default()
    }

    async fn open(&self, session: &ControlSession) -> Result<Box<dyn DeviceSession>, Problem> {
        let mut stream = self.connect().await?;
        exchange::<()>(&mut stream, json!({"op": "open", "session": session})).await?;
        Ok(Box::new(MacSession(Some(stream))))
    }
}

struct MacSession(Option<Connection>);

#[async_trait]
impl DeviceSession for MacSession {
    async fn observe(&mut self) -> Result<ControlObservation, Problem> {
        let mut stream = self.0.take().ok_or_else(closed)?;
        let observation = exchange(&mut stream, json!({"op": "observe"})).await?;
        self.0 = Some(stream);
        Ok(observation)
    }

    async fn observe_with_frame(&mut self) -> Result<DeviceView, Problem> {
        let mut stream = self.0.take().ok_or_else(closed)?;
        let observation = exchange(
            &mut stream,
            json!({"op":"observe", "include_screenshot":true}),
        )
        .await?;
        self.0 = Some(stream);
        Ok(observation)
    }

    async fn execute(
        &mut self,
        proposal: &ControlProposal,
        permit: &ExecutionPermit<'_>,
    ) -> Result<(), Problem> {
        permit.check()?;
        let mut stream = self.0.take().ok_or_else(closed)?;
        let expires_at_ms = Utc::now().timestamp_millis() + permit.remaining().as_millis() as i64;
        // Dropping the stream also revokes the companion's live socket check.
        tokio::select! {
            biased;
            _ = permit.revoked() => {
                permit.check()?;
                return Err(closed());
            }
            result = exchange::<()>(&mut stream, json!({
                "op": "execute", "proposal": proposal, "expires_at_ms": expires_at_ms
            })) => result?,
        }
        self.0 = Some(stream);
        Ok(())
    }

    async fn stop(&mut self) {
        self.0 = None;
    }
}

async fn exchange<T: DeserializeOwned>(
    connection: &mut Connection,
    request: Value,
) -> Result<T, Problem> {
    let response_limit = response_limit(&request, MESSAGE_LIMIT);
    let mut request = serde_json::to_vec(&request).map_err(|_| unavailable())?;
    request.push(b'\n');
    if request.len() > MESSAGE_LIMIT {
        return Err(unavailable());
    }
    let response = timeout(REQUEST_TIMEOUT, async {
        connection.write_all(&request).await?;
        let mut response = Vec::new();
        connection
            .take(response_limit as u64)
            .read_until(b'\n', &mut response)
            .await?;
        Ok::<_, io::Error>(response)
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    if response.last() != Some(&b'\n') {
        return Err(unavailable());
    }
    let mut response: Value = serde_json::from_slice(&response).map_err(|_| unavailable())?;
    if let Some(error) = response.get_mut("error") {
        return Err(serde_json::from_value(error.take()).map_err(|_| unavailable())?);
    }
    serde_json::from_value(response["value"].take()).map_err(|_| unavailable())
}

fn unavailable() -> Problem {
    problem(
        "control_device_unavailable",
        "The macOS companion is unavailable or the device result is uncertain.",
    )
}
