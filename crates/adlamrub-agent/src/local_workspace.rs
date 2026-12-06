//! Owner-approved read access to one local directory for the lifetime of a run.

use std::{
    collections::HashMap,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use adlamrub_contracts::{ApprovalAction, Problem, ToolAccess, ToolScope, workspace_read_tools};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Mutex,
    time::timeout,
};
use uuid::Uuid;

use crate::agent::{
    Invocation, PreparedAction, ToolProvider, ToolRequest, ToolSet, ToolSpec, problem,
};

const REQUEST: &str = "workspace_request_folder";
const SHELL: &str = "mcp__workspace__run_shell";
const OUTPUT_LIMIT: u64 = 16 * 1024;
const SHELL_STREAM_LIMIT: u64 = 4 * 1024;
const SHELL_DEFAULT_SECONDS: u64 = 10;

pub struct LocalWorkspace {
    inner: Box<dyn ToolProvider>,
    docker: Arc<Reader>,
}

struct Reader {
    host: String,
    image: String,
    home: PathBuf,
    user: String,
}

#[derive(Clone)]
struct Folder {
    path: PathBuf,
    device: u64,
    inode: u64,
}

struct WorkspaceRun {
    inner: Box<dyn ToolSet>,
    docker: Arc<Reader>,
    specs: Vec<ToolSpec>,
    reads: HashMap<String, &'static str>,
    folder: Mutex<Option<Folder>>,
}

impl LocalWorkspace {
    pub async fn new(
        inner: Box<dyn ToolProvider>,
        image: &str,
        uid: u32,
        gid: u32,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        if uid == 0 || gid == 0 {
            return Err("The local workspace reader requires a non-root UID and GID.".into());
        }
        let home = PathBuf::from(std::env::var_os("HOME").ok_or("The local backend needs HOME.")?);
        if !home.is_absolute() {
            return Err("The local backend needs an absolute HOME path.".into());
        }
        let host = docker_host().await?;
        let output = timeout(
            Duration::from_secs(8),
            docker(&host)
                .args(["image", "inspect", "--format", "{{.Id}}", "--", image])
                .output(),
        )
        .await??;
        let id = String::from_utf8(output.stdout)?.trim().to_owned();
        if !output.status.success()
            || !id.strip_prefix("sha256:").is_some_and(|hash| {
                hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        {
            return Err(
                "Build the local workspace sandbox image before starting the backend.".into(),
            );
        }
        Ok(Self {
            inner,
            docker: Arc::new(Reader {
                host,
                image: id,
                home,
                user: format!("{uid}:{gid}"),
            }),
        })
    }
}

async fn docker_host() -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let configured = std::env::var("DOCKER_HOST")
        .ok()
        .filter(|host| !host.is_empty());
    let host = match configured.filter(|_| std::env::var_os("DOCKER_CONTEXT").is_none()) {
        Some(host) => host,
        None => {
            let output = timeout(
                Duration::from_secs(8),
                Command::new("docker")
                    .kill_on_drop(true)
                    .args([
                        "context",
                        "inspect",
                        "--format",
                        "{{.Endpoints.docker.Host}}",
                    ])
                    .output(),
            )
            .await??;
            if !output.status.success() {
                return Err("Could not resolve the local Docker endpoint.".into());
            }
            String::from_utf8(output.stdout)?.trim().into()
        }
    };
    if !host
        .strip_prefix("unix://")
        .is_some_and(|path| Path::new(path).is_absolute())
    {
        return Err("Local folder access requires a local Docker Unix socket.".into());
    }
    Ok(host)
}

fn docker(host: &str) -> Command {
    let mut command = Command::new("docker");
    command
        .env_remove("DOCKER_HOST")
        .env_remove("DOCKER_CONTEXT")
        .args(["--host", host])
        .kill_on_drop(true);
    command
}

#[async_trait]
impl ToolProvider for LocalWorkspace {
    async fn open(&self, invocation: Invocation) -> Result<Box<dyn ToolSet>, Problem> {
        self.open_scoped(invocation, ToolAccess::default()).await
    }

    async fn open_scoped(
        &self,
        invocation: Invocation,
        access: ToolAccess,
    ) -> Result<Box<dyn ToolSet>, Problem> {
        if !access.asks() && access.allows(ToolScope::WorkspaceWrite) {
            return Err(problem(
                "workspace_permission_unavailable",
                "File edits require a configured writable sandbox workspace.",
            ));
        }
        let reads_allowed = access.allows(ToolScope::WorkspaceRead);
        let shell_allowed = access.allows(ToolScope::WorkspaceShell);
        let inner = self
            .inner
            .open_scoped(
                invocation,
                access
                    .without(ToolScope::WorkspaceRead)
                    .without(ToolScope::WorkspaceShell),
            )
            .await?;
        if !reads_allowed && !shell_allowed {
            return Ok(inner);
        }
        let mut specs = inner.specs().to_vec();
        let mut reads = HashMap::new();
        if reads_allowed {
            specs.push(ToolSpec {
                name: REQUEST.into(),
                description: "Request one-time read access to the folder the user asked about. For Desktop, use ~/Desktop. For a different folder, use its absolute or home-relative path. Ask the user to clarify if the folder is unclear. This shows the exact folder for approval before any files are read.".into(),
                parameters: json!({"type":"object","properties":{"path":{"type":"string","minLength":1,"maxLength":1024}},"required":["path"],"additionalProperties":false}),
            });
            for tool in workspace_read_tools() {
                let alias = format!("mcp__workspace__{}", tool.name);
                reads.insert(alias.clone(), tool.name);
                specs.push(ToolSpec {
                    name: alias,
                    description: format!(
                        "{} Requires a folder approved in this run via {REQUEST}.",
                        tool.description
                    ),
                    parameters: tool.schema,
                });
            }
        }
        if shell_allowed {
            specs.push(ToolSpec {
                name: SHELL.into(),
                description: "Propose one exact Bash command in a fresh sandbox. It starts in /tmp, has no network or host files, and loses its scratch files when the command ends.".into(),
                parameters: json!({"type":"object","properties":{
                    "command":{"type":"string","minLength":1,"maxLength":4096},
                    "timeout_seconds":{"type":"integer","minimum":1,"maximum":20},
                },"required":["command"],"additionalProperties":false}),
            });
        }
        Ok(Box::new(WorkspaceRun {
            inner,
            docker: self.docker.clone(),
            specs,
            reads,
            folder: Mutex::new(None),
        }))
    }
}

#[async_trait]
impl ToolSet for WorkspaceRun {
    fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    fn requires_tool_consent(&self, name: &str) -> bool {
        !self.reads.contains_key(name) && self.inner.requires_tool_consent(name)
    }

    async fn prepare_action(&self, request: &ToolRequest<'_>) -> Result<PreparedAction, Problem> {
        if request.name == SHELL {
            let (command, timeout_seconds) = shell_arguments(request)?;
            return Ok(PreparedAction {
                action: ApprovalAction::ShellCommand {
                    workspace: "Disposable sandbox".into(),
                    cwd: "/tmp".into(),
                    command: command.into(),
                    network: "none".into(),
                    timeout_seconds,
                    input_files: vec![],
                    destructive: adlamrub_contracts::destructive_command(command),
                },
                binding: None,
            });
        }
        if request.name != REQUEST {
            return self.inner.prepare_action(request).await;
        }
        let raw = request.arguments["path"]
            .as_str()
            .ok_or_else(invalid_path)?;
        let path = requested_path(&self.docker.home, raw)?;
        let path = path.to_str().ok_or_else(invalid_path)?.to_owned();
        Ok(PreparedAction {
            action: ApprovalAction::WorkspaceFolder { path: path.clone() },
            binding: Some(path),
        })
    }

    async fn call_approved(
        &self,
        request: ToolRequest<'_>,
        binding: Option<String>,
    ) -> Result<Value, Problem> {
        if request.name == SHELL {
            let (command, seconds) = shell_arguments(&request)?;
            return self.docker.shell(command, seconds).await;
        }
        if request.name != REQUEST {
            return self.inner.call_approved(request, binding).await;
        }
        let path = binding
            .ok_or_else(|| problem("approval_required", "Approve the exact folder first."))?;
        let folder = Folder::identify(PathBuf::from(&path))?;
        *self.folder.lock().await = Some(folder);
        Ok(json!({"folder":path,"access":"read_only","use_relative_paths":true}))
    }

    async fn call(&self, request: ToolRequest<'_>) -> Result<Value, Problem> {
        if matches!(request.name, REQUEST | SHELL) {
            return Err(problem(
                "approval_required",
                "This action requires approval.",
            ));
        }
        let Some(operation) = self.reads.get(request.name) else {
            return self.inner.call(request).await;
        };
        let folder = self.folder.lock().await.clone().ok_or_else(|| {
            problem(
                "workspace_folder_required",
                "Request and wait for approval of the folder first.",
            )
        })?;
        self.docker.read(&folder, operation, &request).await
    }

    async fn close(&self) {
        self.folder.lock().await.take();
        self.inner.close().await;
    }
}

fn shell_arguments<'a>(request: &'a ToolRequest<'_>) -> Result<(&'a str, u64), Problem> {
    let command = request
        .arguments
        .get("command")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty() && !value.contains('\0'))
        .ok_or_else(|| problem("invalid_tool_arguments", "Enter a Bash command."))?;
    let seconds = request
        .arguments
        .get("timeout_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(SHELL_DEFAULT_SECONDS);
    if !(1..=20).contains(&seconds) {
        return Err(problem(
            "invalid_tool_arguments",
            "Use a time limit between 1 and 20 seconds.",
        ));
    }
    Ok((command, seconds))
}

fn requested_path(home: &Path, raw: &str) -> Result<PathBuf, Problem> {
    if raw.trim().is_empty() || raw.contains(',') || raw.chars().any(char::is_control) {
        return Err(invalid_path());
    }
    let input = if let Some(relative) = raw.strip_prefix("~/") {
        home.join(relative.trim_start_matches('/'))
    } else if raw == "~" {
        home.to_owned()
    } else {
        let path = Path::new(raw);
        if path.is_absolute() {
            path.to_owned()
        } else {
            home.join(path)
        }
    };
    if input
        .components()
        .any(|part| matches!(part, Component::ParentDir))
        || (!Path::new(raw).is_absolute() && matches!(raw, "." | "./"))
    {
        return Err(invalid_path());
    }
    let path: PathBuf = input.components().collect();
    if path.parent().is_none() || path.to_str().is_none_or(|path| path.contains(',')) {
        return Err(invalid_path());
    }
    Ok(path)
}

fn invalid_path() -> Problem {
    problem(
        "workspace_invalid_folder",
        "Specify a folder using an absolute or home-relative path without parent segments.",
    )
}

impl Folder {
    fn identify(path: PathBuf) -> Result<Self, Problem> {
        let unavailable = || {
            problem(
                "workspace_folder_unavailable",
                "The approved folder could not be opened.",
            )
        };
        let canonical = path.canonicalize().map_err(|_| unavailable())?;
        if canonical != path {
            return Err(problem(
                "workspace_folder_redirected",
                "The chosen path redirects to a different folder. Approve the actual folder path.",
            ));
        }
        let info = canonical.metadata().map_err(|_| unavailable())?;
        if !info.is_dir() {
            return Err(unavailable());
        }
        Ok(Self {
            path,
            device: info.dev(),
            inode: info.ino(),
        })
    }

    fn verify(&self) -> Result<(), Problem> {
        let current = Self::identify(self.path.clone())?;
        if current.device != self.device || current.inode != self.inode {
            return Err(problem(
                "workspace_folder_changed",
                "The folder changed. Request approval for it again.",
            ));
        }
        Ok(())
    }
}

impl Reader {
    fn job(&self, purpose: &str) -> Command {
        let name = format!("adlamrub-{purpose}-{}", Uuid::new_v4().simple());
        let mut command = docker(&self.host);
        command.args([
            "run",
            "--rm",
            "--init",
            "--pull=never",
            "--name",
            &name,
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges:true",
            "--pids-limit=32",
            "--memory=128m",
            "--memory-swap=128m",
            "--cpus=1",
            "--log-driver=none",
            "--user",
            &self.user,
        ]);
        command
    }

    async fn read(
        &self,
        folder: &Folder,
        operation: &str,
        request: &ToolRequest<'_>,
    ) -> Result<Value, Problem> {
        folder.verify()?;
        let mount = format!(
            "type=bind,source={},target=/workspace,readonly,bind-recursive=disabled",
            folder.path.display()
        );
        let unavailable = || {
            problem(
                "workspace_read_failed",
                "The local sandbox could not read the approved folder.",
            )
        };
        let body = json!({"name":operation,"arguments":request.arguments}).to_string();
        let mut child = self
            .job("read")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .args([
                "-i",
                "--mount",
                &mount,
                "--workdir",
                "/workspace",
                "--entrypoint",
                "/usr/bin/timeout",
                &self.image,
                "--kill-after=1s",
                "8s",
                "/usr/local/bin/adlamrub-sandbox",
                "operation",
            ])
            .spawn()
            .map_err(|_| unavailable())?;
        let mut stdin = child.stdin.take().ok_or_else(unavailable)?;
        stdin
            .write_all(body.as_bytes())
            .await
            .map_err(|_| unavailable())?;
        drop(stdin);
        let mut body = Vec::new();
        child
            .stdout
            .take()
            .ok_or_else(unavailable)?
            .take(OUTPUT_LIMIT + 1)
            .read_to_end(&mut body)
            .await
            .map_err(|_| unavailable())?;
        if body.len() as u64 > OUTPUT_LIMIT
            || !child.wait().await.map_err(|_| unavailable())?.success()
        {
            return Err(unavailable());
        }
        let result: Result<Value, Problem> =
            serde_json::from_slice(&body).map_err(|_| unavailable())?;
        result.map(|value| json!({"structured_content":value}))
    }

    async fn shell(&self, command: &str, seconds: u64) -> Result<Value, Problem> {
        let unavailable = || {
            problem(
                "sandbox_unavailable",
                "The command sandbox could not finish.",
            )
        };
        let mut child = self
            .job("command")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args([
                "--tmpfs",
                "/tmp:rw,nosuid,nodev,noexec,size=32m",
                "--workdir",
                "/tmp",
                "--entrypoint",
                "/usr/bin/timeout",
                &self.image,
                "--kill-after=1s",
                &format!("{seconds}s"),
                "/bin/bash",
                "--noprofile",
                "--norc",
                "-c",
                command,
            ])
            .spawn()
            .map_err(|_| unavailable())?;
        let stdout = child.stdout.take().ok_or_else(unavailable)?;
        let stderr = child.stderr.take().ok_or_else(unavailable)?;
        let (stdout, stderr) = tokio::try_join!(shell_output(stdout), shell_output(stderr))?;
        let code = child
            .wait()
            .await
            .map_err(|_| unavailable())?
            .code()
            .ok_or_else(unavailable)?;
        if matches!(code, 124 | 137) {
            return Err(problem(
                "sandbox_timeout",
                "The command reached its sandbox time limit.",
            ));
        }
        Ok(json!({"exit_code":code,"stdout":stdout,"stderr":stderr}))
    }
}

async fn shell_output(stream: impl tokio::io::AsyncRead + Unpin) -> Result<String, Problem> {
    let mut bytes = Vec::new();
    stream
        .take(SHELL_STREAM_LIMIT + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| {
            problem(
                "sandbox_unavailable",
                "The command output could not be read.",
            )
        })?;
    if bytes.len() as u64 > SHELL_STREAM_LIMIT {
        return Err(problem(
            "sandbox_output_limit",
            "The command output exceeded 4 KiB.",
        ));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_resolves_desktop_lexically_without_accessing_it() {
        let home = Path::new("/does-not-exist/home");
        assert_eq!(
            requested_path(home, "~/Desktop").unwrap(),
            home.join("Desktop")
        );
        assert_eq!(
            requested_path(home, "Documents/Course Work").unwrap(),
            home.join("Documents/Course Work")
        );
        for path in ["/", ".", "~/../other", "/safe,source=/etc", "~/a\nb", " "] {
            assert!(requested_path(home, path).is_err(), "{path:?}");
        }
    }
}
