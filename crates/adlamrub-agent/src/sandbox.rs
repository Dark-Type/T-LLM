use std::{
    collections::HashSet,
    future::Future,
    io::{self, Read},
    pin::Pin,
    process::{Output, Stdio},
    time::Duration,
};

use adlamrub_contracts::Problem;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};
use uuid::Uuid;

use crate::{
    agent::{ToolSpec, problem},
    workspace::{Workspace, access_error, relative_path},
};

pub(crate) const LINUX_TOOL: &str = "linux_shell";
pub(crate) const WINDOWS_TOOL: &str = "powershell";
const LABEL: &str = "io.adlamrub.sandbox=true";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_TIMEOUT: u64 = 20;
const MAX_FILES: usize = 32;
const INPUT_BYTES: usize = 1024 * 1024;
const COMMAND_BYTES: usize = 8 * 1024;
const OUTPUT_BYTES: usize = 4096;
const ENCODED_STREAM_BYTES: usize = 6500;
const BOOTSTRAP: &str = "/usr/bin/base64 -d | /bin/tar --no-same-owner --no-same-permissions -xf - -C /sandbox; cd /sandbox/work; exec /bin/sh /sandbox/command.sh";

pub(crate) type Cancellation<'a> = Pin<&'a mut (dyn Future<Output = Result<(), Problem>> + Send)>;

#[derive(Clone)]
pub(crate) struct ShellSandbox {
    image: String,
    endpoint: String,
    platform: ShellPlatform,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShellPlatform {
    Linux,
    Windows,
}

impl ShellPlatform {
    fn os(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Windows => "windows",
        }
    }

    fn limits(self) -> (u64, u64) {
        match self {
            Self::Linux => (MAX_TIMEOUT, MAX_TIMEOUT),
            Self::Windows => (60, 120),
        }
    }

    fn script_name(self) -> &'static str {
        match self {
            Self::Linux => "command.sh",
            Self::Windows => "command.ps1",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShellArgs {
    pub(crate) command: String,
    #[serde(default)]
    pub(crate) files: Vec<String>,
    pub(crate) timeout_seconds: Option<u64>,
}

impl ShellSandbox {
    pub(crate) async fn new(
        image: &str,
        platform: ShellPlatform,
        endpoint: Option<&str>,
    ) -> Result<Self, &'static str> {
        if image.is_empty() || image.starts_with('-') {
            return Err("Configure a valid local sandbox image.");
        }
        if platform == ShellPlatform::Windows && !cfg!(windows) {
            return Err("The native PowerShell runner requires a Windows host.");
        }
        let endpoint = match endpoint {
            Some(endpoint) if local_endpoint(endpoint) => endpoint.to_owned(),
            Some(_) => {
                return Err("Shell runners require a local Docker socket or Windows named pipe.");
            }
            None => discover_endpoint().await?,
        };
        let info = control(Some(&endpoint), &["info", "--format", "{{json .}}"])
            .await
            .map_err(|_| "Could not reach the configured Docker engine.")?;
        let capabilities: Value = serde_json::from_slice(&info.stdout).unwrap_or_default();
        if !info.status.success() || capabilities["OSType"] != platform.os() {
            return Err("The configured Docker engine does not match the shell OS.");
        }
        if platform == ShellPlatform::Linux
            && ["MemoryLimit", "SwapLimit", "CpuCfsQuota", "PidsLimit"]
                .iter()
                .any(|key| capabilities[*key] != true)
        {
            return Err(
                "Linux shell requires a Linux Docker Engine with memory, swap, CPU and PID limits.",
            );
        }
        if platform == ShellPlatform::Linux
            && !capabilities["SecurityOptions"]
                .as_array()
                .is_some_and(|options| {
                    options.iter().filter_map(Value::as_str).any(|option| {
                        (option == "name=seccomp" || option.starts_with("name=seccomp,"))
                            && !option.contains("profile=unconfined")
                    })
                })
        {
            return Err("Linux shell requires Docker's seccomp filtering.");
        }
        let inspect = control(
            Some(&endpoint),
            &["image", "inspect", "--format", "{{json .}}", image],
        )
        .await
        .map_err(|_| "Could not inspect the local sandbox image.")?;
        if !inspect.status.success() {
            return Err(
                "Sandbox image is unavailable locally. Pull or build it before enabling the shell.",
            );
        }
        let config: Value = serde_json::from_slice(&inspect.stdout)
            .map_err(|_| "Docker returned invalid sandbox image metadata.")?;
        let id = config["Id"]
            .as_str()
            .filter(|id| {
                id.strip_prefix("sha256:").is_some_and(|hash| {
                    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
            })
            .ok_or("Docker returned an invalid sandbox image ID.")?;
        if config["Os"] != platform.os()
            || !config["Config"]["Volumes"].is_null()
                && !config["Config"]["Volumes"]
                    .as_object()
                    .is_some_and(Map::is_empty)
        {
            return Err("Use a matching sandbox image without declared volumes.");
        }
        Ok(Self {
            image: id.into(),
            endpoint,
            platform,
        })
    }

    pub(crate) fn spec(&self) -> ToolSpec {
        let (tool, language, description) = match self.platform {
            ShellPlatform::Linux => (
                LINUX_TOOL,
                "POSIX shell script",
                "Run a POSIX shell script inside an isolated Linux container.",
            ),
            ShellPlatform::Windows => (
                WINDOWS_TOOL,
                "PowerShell 7 script",
                "Run a native PowerShell 7 script inside a Hyper-V-isolated Windows container.",
            ),
        };
        let (default, max) = self.platform.limits();
        ToolSpec {
            name: tool.into(),
            description: format!(
                "{description} Optional workspace files are copied into a temporary working directory. File changes are discarded and the container has no external network."
            ),
            parameters: json!({"type":"object","properties":{
                "command":{"type":"string","description":language},
                "files":{"type":"array","maxItems":MAX_FILES,"items":{"type":"string"},"description":"Exact workspace-relative regular files to copy, using forward slashes."},
                "timeout_seconds":{"type":"integer","minimum":1,"maximum":max,"default":default}
            },"required":["command"],"additionalProperties":false}),
        }
    }

    pub(crate) async fn run(
        &self,
        run_id: Uuid,
        arguments: Map<String, Value>,
        workspace: Option<Workspace>,
        mut cancelled: Cancellation<'_>,
    ) -> Result<Value, Problem> {
        let args = self.review(arguments)?;
        let seconds = args.timeout_seconds.expect("reviewed shell deadline");
        let platform = self.platform;
        let archive = tokio::select! {
            biased;
            result = &mut cancelled => return result.and_then(|_| Err(cancelled_error())),
            result = tokio::task::spawn_blocking(move || archive(args, workspace.as_ref(), platform.script_name())) => {
                result.map_err(|_| runner_error())??
            }
        };
        let name = format!("adlamrub-shell-{}", Uuid::new_v4().simple());
        let mut cleanup = ContainerCleanup::new(&self.endpoint, &name);
        let run_label = format!("io.adlamrub.run={run_id}");
        let watchdog = match platform {
            ShellPlatform::Linux => format!("{}s", seconds + 2),
            ShellPlatform::Windows => format!("ADLAMRUB_SHELL_WATCHDOG={}", seconds + 2),
        };
        let bootstrap = if platform == ShellPlatform::Windows {
            let bytes: Vec<_> = include_str!("windows_shell_bootstrap.ps1")
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            STANDARD.encode(bytes)
        } else {
            String::new()
        };
        let create = control(
            Some(&self.endpoint),
            &self.create_args(&name, &run_label, &watchdog, &bootstrap),
        )
        .await;
        if !create.as_ref().is_ok_and(|output| output.status.success()) {
            match create {
                Ok(output) => {
                    tracing::warn!(container = %name, status = %output.status, "Docker container creation failed")
                }
                Err(error) => {
                    tracing::warn!(container = %name, %error, "Docker container creation did not complete")
                }
            }
            if !remove(&self.endpoint, &name).await {
                tracing::warn!(container = %name, "sandbox create failed and cleanup could not be confirmed");
            }
            return Err(runner_error());
        }
        if platform == ShellPlatform::Windows && !self.verify_windows_isolation(&name).await {
            if !remove(&self.endpoint, &name).await {
                tracing::warn!(container = %name, "unstarted Windows sandbox could not be removed");
            }
            return Err(problem(
                "sandbox_isolation_unavailable",
                "Docker did not confirm Hyper-V isolation with networking disabled.",
            ));
        }
        // The Docker stdin stream has a detach-key escape sequence. ASCII keeps
        // binary workspace files from being interpreted as control input.
        let payload = STANDARD.encode(archive);
        let attached = tokio::select! {
            biased;
            result = &mut cancelled => result.and_then(|_| Err(cancelled_error())),
            result = timeout(Duration::from_secs(seconds), attach(&self.endpoint, &name, payload.as_bytes())) => {
                match result {
                    Ok(result) => result.map(Some).map_err(|error| {
                        tracing::warn!(container = %name, %error, "Docker attachment failed");
                        runner_error()
                    }),
                    Err(_) => Ok(None),
                }
            }
        };
        let outcome = match attached {
            Ok(Some((stdout, stderr))) => self.read_exit(&name, stdout, stderr).await,
            Ok(None) => Ok(json!({
                "exit_code": null, "timed_out": true, "oom_killed": false,
                "stdout": "", "stderr": "",
                "stdout_truncated": true, "stderr_truncated": true
            })),
            Err(error) => Err(error),
        };
        if !remove(&self.endpoint, &name).await {
            tracing::error!(container = %name, "sandbox container cleanup could not be confirmed");
            return Err(problem(
                "sandbox_cleanup_failed",
                "Docker could not confirm container cleanup.",
            ));
        }
        cleanup.armed = false;
        outcome
    }

    pub(crate) fn review(&self, arguments: Map<String, Value>) -> Result<ShellArgs, Problem> {
        let mut args: ShellArgs =
            serde_json::from_value(Value::Object(arguments)).map_err(|_| invalid_args())?;
        let (default, max) = self.platform.limits();
        let seconds = args.timeout_seconds.unwrap_or(default);
        if args.command.trim().is_empty()
            || args.command.len() > COMMAND_BYTES
            || args.command.contains('\0')
            || args.files.len() > MAX_FILES
            || !(1..=max).contains(&seconds)
        {
            return Err(invalid_args());
        }
        for path in &args.files {
            relative_path(path)?;
        }
        args.timeout_seconds = Some(seconds);
        Ok(args)
    }

    fn create_args<'a>(
        &'a self,
        name: &'a str,
        run_label: &'a str,
        duration: &'a str,
        bootstrap: &'a str,
    ) -> Vec<&'a str> {
        if self.platform == ShellPlatform::Windows {
            return vec![
                "container",
                "create",
                "--name",
                name,
                "--label",
                LABEL,
                "--label",
                run_label,
                "--pull",
                "never",
                "--restart",
                "no",
                "--interactive",
                "--isolation",
                "hyperv",
                "--network",
                "none",
                "--user",
                "ContainerUser",
                "--memory",
                "2g",
                "--cpu-count",
                "1",
                "--storage-opt",
                "size=2G",
                "--log-driver",
                "none",
                "--no-healthcheck",
                "--env",
                duration,
                "--entrypoint",
                r"C:\Program Files\powershell\pwsh.exe",
                &self.image,
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-OutputFormat",
                "Text",
                "-EncodedCommand",
                bootstrap,
            ];
        }
        vec![
            "container",
            "create",
            "--name",
            name,
            "--label",
            LABEL,
            "--label",
            run_label,
            "--pull",
            "never",
            "--restart",
            "no",
            "--interactive",
            "--init",
            "--network",
            "none",
            "--ipc",
            "none",
            "--cgroupns",
            "private",
            "--read-only",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--user",
            "65534:65534",
            "--pids-limit",
            "64",
            "--memory",
            "256m",
            "--memory-swap",
            "256m",
            "--cpus",
            "1",
            "--ulimit",
            "nofile=256:256",
            "--tmpfs",
            "/sandbox:rw,nosuid,nodev,noexec,size=16m,mode=1777",
            "--tmpfs",
            "/tmp:rw,nosuid,nodev,noexec,size=16m,mode=1777",
            "--log-driver",
            "none",
            "--no-healthcheck",
            "--entrypoint",
            "/usr/bin/env",
            &self.image,
            "-i",
            "PATH=/usr/bin:/bin",
            "HOME=/tmp",
            "LANG=C.UTF-8",
            "/usr/bin/timeout",
            "--kill-after=1s",
            duration,
            "/bin/sh",
            "-ec",
            BOOTSTRAP,
        ]
    }

    async fn verify_windows_isolation(&self, name: &str) -> bool {
        let Ok(result) = control(
            Some(&self.endpoint),
            &[
                "container",
                "inspect",
                "--format",
                "{{json .HostConfig}}",
                name,
            ],
        )
        .await
        else {
            return false;
        };
        result.status.success()
            && serde_json::from_slice::<Value>(&result.stdout)
                .is_ok_and(|config| windows_isolation(&config))
    }

    async fn read_exit(
        &self,
        name: &str,
        stdout: Captured,
        stderr: Captured,
    ) -> Result<Value, Problem> {
        let inspect = control(
            Some(&self.endpoint),
            &["container", "inspect", "--format", "{{json .State}}", name],
        )
        .await
        .map_err(|_| runner_error())?;
        if !inspect.status.success() {
            return Err(runner_error());
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct State {
            status: String,
            exit_code: i64,
            error: String,
            #[serde(rename = "OOMKilled")]
            oom_killed: bool,
        }
        let state: State = serde_json::from_slice(&inspect.stdout).map_err(|_| runner_error())?;
        if state.status == "created" {
            tracing::warn!(container = %name, error = %state.error, "sandbox container did not start");
            return Err(problem(
                "sandbox_start_failed",
                "Docker created the container but could not start it. Check the container engine logs.",
            ));
        }
        if state.status != "exited" || !state.error.is_empty() {
            tracing::warn!(container = %name, status = %state.status, error = %state.error, "sandbox container did not exit normally");
            return Err(runner_error());
        }
        let (stdout, stdout_truncated) = stdout.into_text();
        let (stderr, stderr_truncated) = stderr.into_text();
        Ok(json!({
            "exit_code": state.exit_code,
            "timed_out": false,
            "oom_killed": state.oom_killed,
            "stdout": stdout, "stderr": stderr,
            "stdout_truncated": stdout_truncated, "stderr_truncated": stderr_truncated
        }))
    }
}

fn windows_isolation(config: &Value) -> bool {
    config["Isolation"] == "hyperv"
        && config["NetworkMode"] == "none"
        && config["Privileged"] == false
        && config["Memory"] == 2 * 1024 * 1024 * 1024u64
        && config["CpuCount"] == 1
        && config["StorageOpt"]["size"] == "2G"
        && ["Mounts", "Binds", "VolumesFrom"]
            .iter()
            .all(|key| config[*key].is_null() || config[*key].as_array().is_some_and(Vec::is_empty))
}

fn archive(
    args: ShellArgs,
    workspace: Option<&Workspace>,
    script_name: &str,
) -> Result<Vec<u8>, Problem> {
    let mut tar = tar::Builder::new(Vec::new());
    add_entry(&mut tar, "work", tar::EntryType::Directory, &[])?;
    add_entry(
        &mut tar,
        script_name,
        tar::EntryType::Regular,
        args.command.as_bytes(),
    )?;
    let mut remaining = INPUT_BYTES;
    let mut seen = HashSet::new();
    for path in args.files {
        let workspace = workspace.ok_or_else(|| {
            problem(
                "sandbox_no_workspace",
                "Configure a workspace to copy input files.",
            )
        })?;
        let file_path = relative_path(&path)?;
        if !seen.insert(file_path.clone()) {
            return Err(invalid_args());
        }
        let (file, metadata) = workspace.open_file(&file_path, false)?;
        if metadata.len() > remaining as u64 {
            return Err(input_limit());
        }
        let mut bytes = Vec::new();
        file.take(remaining as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(access_error)?;
        if bytes.len() > remaining {
            return Err(input_limit());
        }
        remaining -= bytes.len();
        add_entry(
            &mut tar,
            &format!("work/{path}"),
            tar::EntryType::Regular,
            &bytes,
        )?;
    }
    tar.into_inner().map_err(|_| runner_error())
}

fn add_entry(
    tar: &mut tar::Builder<Vec<u8>>,
    path: &str,
    kind: tar::EntryType,
    content: &[u8],
) -> Result<(), Problem> {
    let mut header = tar::Header::new_gnu();
    header.set_mode(if kind.is_dir() { 0o700 } else { 0o600 });
    header.set_entry_type(kind);
    header.set_size(content.len() as u64);
    tar.append_data(&mut header, path, content)
        .map_err(|_| runner_error())
}

async fn discover_endpoint() -> Result<String, &'static str> {
    let endpoint = if std::env::var_os("DOCKER_CONTEXT").is_none_or(|value| value.is_empty())
        && let Some(host) = std::env::var_os("DOCKER_HOST").filter(|value| !value.is_empty())
    {
        host.into_string()
            .map_err(|_| "Docker endpoint must be UTF-8.")?
    } else {
        let output = control(
            None,
            &[
                "context",
                "inspect",
                "--format",
                "{{.Endpoints.docker.Host}}",
            ],
        )
        .await
        .map_err(|_| "Could not read the active Docker context.")?;
        if !output.status.success() {
            return Err("Could not read the active Docker context.");
        }
        String::from_utf8(output.stdout)
            .map_err(|_| "Docker endpoint must be UTF-8.")?
            .trim()
            .to_owned()
    };
    if !local_endpoint(&endpoint) {
        return Err("Linux shell requires a local Docker socket or Windows named pipe.");
    }
    Ok(endpoint)
}

fn local_endpoint(endpoint: &str) -> bool {
    endpoint
        .strip_prefix("unix://")
        .is_some_and(|path| path.starts_with('/') && !path.starts_with("//") && path.len() > 1)
        || endpoint
            .strip_prefix("npipe:////./pipe/")
            .is_some_and(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            })
}

fn docker_command(endpoint: Option<&str>) -> Command {
    let mut command = Command::new("docker");
    if let Some(endpoint) = endpoint {
        command
            .args(["--host", endpoint])
            .env_remove("DOCKER_CONTEXT")
            .env_remove("DOCKER_HOST")
            .env_remove("DOCKER_TLS")
            .env_remove("DOCKER_TLS_VERIFY")
            .env_remove("DOCKER_CERT_PATH");
    }
    command
}

async fn control(endpoint: Option<&str>, args: &[&str]) -> io::Result<Output> {
    timeout(
        CONTROL_TIMEOUT,
        docker_command(endpoint)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await?
}

async fn remove(endpoint: &str, name: &str) -> bool {
    for _ in 0..2 {
        if control(
            Some(endpoint),
            &["container", "rm", "--force", "--volumes", name],
        )
        .await
        .is_ok_and(|result| {
            result.status.success()
                || result
                    .stderr
                    .windows(17)
                    .any(|window| window == b"No such container")
        }) {
            return true;
        }
    }
    false
}

struct ContainerCleanup {
    endpoint: String,
    name: String,
    armed: bool,
}

impl ContainerCleanup {
    fn new(endpoint: &str, name: &str) -> Self {
        Self {
            endpoint: endpoint.to_owned(),
            name: name.to_owned(),
            armed: true,
        }
    }
}

impl Drop for ContainerCleanup {
    fn drop(&mut self) {
        if self.armed
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let (endpoint, name) = (self.endpoint.clone(), self.name.clone());
            runtime.spawn(async move {
                if !remove(&endpoint, &name).await {
                    tracing::warn!(container = %name, "sandbox cleanup after cancellation could not be confirmed");
                }
            });
        }
    }
}

async fn attach(endpoint: &str, name: &str, archive: &[u8]) -> io::Result<(Captured, Captured)> {
    let mut child = docker_command(Some(endpoint))
        .args([
            "container",
            "start",
            "--attach",
            "--interactive",
            "--detach-keys",
            "ctrl-p,ctrl-q",
            name,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (_, _, stdout, stderr) = tokio::try_join!(
        async move {
            stdin.write_all(archive).await?;
            stdin.shutdown().await
        },
        child.wait(),
        capture(stdout),
        capture(stderr),
    )?;
    Ok((stdout, stderr))
}

struct Captured {
    bytes: Vec<u8>,
    truncated: bool,
}

async fn capture(mut stream: impl AsyncRead + Unpin) -> io::Result<Captured> {
    let mut bytes = Vec::new();
    let mut truncated = false;
    let mut buffer = [0; OUTPUT_BYTES];
    loop {
        let read = stream.read(&mut buffer).await?;
        if read == 0 {
            return Ok(Captured { bytes, truncated });
        }
        let keep = read.min(OUTPUT_BYTES - bytes.len());
        bytes.extend_from_slice(&buffer[..keep]);
        truncated |= keep < read;
    }
}

impl Captured {
    fn into_text(self) -> (String, bool) {
        let mut text = String::from_utf8_lossy(&self.bytes).into_owned();
        let mut truncated = self.truncated;
        while json!(text).to_string().len() > ENCODED_STREAM_BYTES {
            let mut end = text.len() / 2;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            truncated = true;
        }
        (text, truncated)
    }
}

fn invalid_args() -> Problem {
    problem(
        "invalid_tool_arguments",
        "Provide a shell command up to 8 KiB, up to 32 files and a timeout allowed by the selected tool.",
    )
}

fn input_limit() -> Problem {
    problem(
        "sandbox_input_limit",
        "Sandbox input files exceed the 1 MiB snapshot limit.",
    )
}

fn runner_error() -> Problem {
    problem(
        "sandbox_unavailable",
        "Docker could not complete the sandbox operation.",
    )
}

fn cancelled_error() -> Problem {
    problem("cancelled", "The run was cancelled.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_shell_requires_confirmed_hyperv_and_no_shares() {
        let sandbox = ShellSandbox {
            image: "sha256:example".into(),
            endpoint: "npipe:////./pipe/docker_engine".into(),
            platform: ShellPlatform::Windows,
        };
        let args = sandbox.create_args(
            "test",
            "io.adlamrub.run=test",
            "ADLAMRUB_SHELL_WATCHDOG=62",
            "trusted-bootstrap",
        );
        for pair in [
            ["--isolation", "hyperv"],
            ["--network", "none"],
            ["--user", "ContainerUser"],
            ["--storage-opt", "size=2G"],
            ["-EncodedCommand", "trusted-bootstrap"],
        ] {
            assert!(args.windows(2).any(|window| window == pair));
        }
        for flag in ["--privileged", "--mount", "--volume", "--env-file"] {
            assert!(!args.contains(&flag));
        }
        let config = json!({
            "Isolation": "hyperv", "NetworkMode": "none", "Privileged": false,
            "Memory": 2147483648u64, "CpuCount": 1, "StorageOpt":{"size":"2G"}, "Binds": null
        });
        assert!(windows_isolation(&config));
        for (field, unsafe_value) in [
            ("Isolation", json!("process")),
            ("NetworkMode", json!("nat")),
            ("Binds", json!(["C:\\Host:C:\\Host"])),
            ("Memory", json!(0)),
            ("StorageOpt", json!({})),
            ("Privileged", json!(true)),
        ] {
            let mut changed = config.clone();
            changed[field] = unsafe_value;
            assert!(!windows_isolation(&changed), "{field}");
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires host PowerShell 7 and tar for a trusted bootstrap fixture"]
    async fn windows_bootstrap_preserves_stdio_and_scrubs_environment() {
        let temp = std::env::temp_dir().join(format!("adlamrub-bootstrap-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&temp).unwrap();
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let fixture = Fixture(temp);
        std::fs::write(fixture.0.join("fixture.txt"), "snapshot").unwrap();
        let workspace = Workspace::open(&fixture.0).unwrap();
        let snapshot = archive(ShellArgs {
            command: "if ($env:ADLAMRUB_TEST_SECRET) { exit 98 }; [Console]::Write((Get-Content fixture.txt -Raw)); [Console]::Error.Write('stderr'); exit 7".into(),
            files: vec!["fixture.txt".into()],
            timeout_seconds: None,
        }, Some(&workspace), "command.ps1").unwrap();
        let bytes: Vec<_> = include_str!("windows_shell_bootstrap.ps1")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut child = Command::new("pwsh")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-EncodedCommand",
                &STANDARD.encode(bytes),
            ])
            .env("TEMP", &fixture.0)
            .env("TMP", &fixture.0)
            .env("ADLAMRUB_SHELL_WATCHDOG", "15")
            .env("ADLAMRUB_TEST_SECRET", "must not propagate")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(STANDARD.encode(snapshot).as_bytes())
            .await
            .unwrap();
        drop(stdin);
        let output = timeout(Duration::from_secs(30), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(output.status.code(), Some(7), "{:?}", output);
        assert_eq!(output.stdout, b"snapshot");
        assert_eq!(output.stderr, b"stderr");
    }

    #[test]
    fn sandbox_arguments_keep_command_out_of_docker_argv() {
        let sandbox = ShellSandbox {
            image: "sha256:example".into(),
            endpoint: "unix:///var/run/docker.sock".into(),
            platform: ShellPlatform::Linux,
        };
        let args = sandbox.create_args("sandbox-test", "io.adlamrub.run=test", "2s", "");
        for pair in [
            ["--network", "none"],
            ["--user", "65534:65534"],
            ["--cap-drop", "ALL"],
            ["--security-opt", "no-new-privileges"],
            ["--pull", "never"],
            ["--pids-limit", "64"],
        ] {
            assert!(args.windows(2).any(|window| window == pair));
        }
        for flag in ["--read-only", "--no-healthcheck"] {
            assert!(args.contains(&flag));
        }
        for flag in ["--privileged", "--mount", "--volume", "--env-file"] {
            assert!(!args.contains(&flag));
        }
        let command = "echo $(literal); printf '\"quoted\"'";
        let archive = archive(
            ShellArgs {
                command: command.into(),
                files: vec![],
                timeout_seconds: None,
            },
            None,
            "command.sh",
        )
        .unwrap();
        let mut archive = tar::Archive::new(archive.as_slice());
        let mut entries = archive.entries().unwrap();
        assert_eq!(
            entries.next().unwrap().unwrap().path().unwrap(),
            std::path::Path::new("work")
        );
        let mut script = entries.next().unwrap().unwrap();
        assert_eq!(script.path().unwrap(), std::path::Path::new("command.sh"));
        let mut contents = String::new();
        script.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, command);
        assert!(entries.next().is_none());
    }

    #[tokio::test]
    async fn output_capture_drains_large_stream_and_bounds_json() {
        let data = vec![0; OUTPUT_BYTES * 3];
        let captured = capture(data.as_slice()).await.unwrap();
        assert_eq!(captured.bytes.len(), OUTPUT_BYTES);
        let (text, truncated) = captured.into_text();
        assert!(truncated);
        assert!(json!(text).to_string().len() <= ENCODED_STREAM_BYTES);
    }

    #[test]
    fn docker_endpoint_accepts_only_local_transports() {
        assert!(local_endpoint("unix:///var/run/docker.sock"));
        assert!(local_endpoint("npipe:////./pipe/dockerDesktopLinuxEngine"));
        assert!(!local_endpoint("ssh://build-server"));
        assert!(!local_endpoint("tcp://127.0.0.1:2375"));
        assert!(!local_endpoint("npipe:////build-server/pipe/docker_engine"));
    }
}
