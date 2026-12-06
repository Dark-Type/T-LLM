use std::{env, io, path::Path, process::Stdio, sync::Arc, time::Duration};

use adlamrub_contracts::{ApprovalAction, ClientFile, Problem};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{Mutex, oneshot},
    time::{Instant, timeout, timeout_at},
};
use uuid::Uuid;

use crate::protocol::{MAX_TOOL_OUTPUT, Operation, WORKSPACE, problem};

const MAX_JOB_SECONDS: u64 = 20;
const DEFAULT_JOB_SECONDS: u64 = 10;
const MAX_SHELL_STREAM: usize = 4 * 1024;
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(3);

type Result<T> = std::result::Result<T, Problem>;

pub(crate) struct Runner {
    generation: Uuid,
    image: String,
    compiler: Option<String>,
    workspace: String,
    mount: String,
    user: String,
    network: &'static str,
    active: Mutex<()>,
}

impl Runner {
    pub(crate) async fn from_env()
    -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let workspace = env::var("ADLAMRUB_SANDBOX_WORKSPACE")?;
        let path = Path::new(&workspace);
        if !path.is_absolute()
            || path.parent().is_none()
            || workspace.contains([',', '\n', '\r'])
            || path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(
                "set ADLAMRUB_SANDBOX_WORKSPACE to a dedicated absolute Docker-host directory"
                    .into(),
            );
        }
        let uid: u32 = env::var("ADLAMRUB_SANDBOX_UID")?.parse()?;
        let gid: u32 = env::var("ADLAMRUB_SANDBOX_GID")?.parse()?;
        if uid == 0 || gid == 0 {
            return Err("the sandbox job UID and GID must be nonzero".into());
        }
        let network = match env::var("ADLAMRUB_SANDBOX_NETWORK").as_deref() {
            Ok("none") | Err(env::VarError::NotPresent) => "none",
            Ok("bridge") => "bridge",
            _ => return Err("ADLAMRUB_SANDBOX_NETWORK must be none or bridge".into()),
        };
        let image = image_id(&env::var("ADLAMRUB_SANDBOX_IMAGE")?).await?;
        let compiler = match env::var("ADLAMRUB_SANDBOX_RUST_IMAGE") {
            Ok(image) if !image.is_empty() => Some(image_id(&image).await?),
            Ok(_) | Err(env::VarError::NotPresent) => None,
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            generation: Uuid::new_v4(),
            image,
            compiler,
            mount: format!(
                "type=bind,source={workspace},target={WORKSPACE},bind-recursive=disabled"
            ),
            workspace,
            user: format!("{uid}:{gid}"),
            network,
            active: Mutex::new(()),
        })
    }

    pub(crate) fn has_compiler(&self) -> bool {
        self.compiler.is_some()
    }

    fn binding(&self, operation: &Operation) -> String {
        let mut digest = Sha256::new();
        digest.update(self.generation.as_bytes());
        digest.update(serde_json::to_vec(operation).expect("sandbox operation serializes"));
        format!("{:x}", digest.finalize())
    }

    pub(crate) fn valid_binding(&self, operation: &Operation, binding: Option<&str>) -> bool {
        binding.is_some_and(|value| {
            bool::from(value.as_bytes().ct_eq(self.binding(operation).as_bytes()))
        })
    }

    pub(crate) async fn preview(self: &Arc<Self>, operation: Operation) -> Result<Value> {
        let binding = self.binding(&operation);
        let workspace = self.workspace.clone();
        let action = match operation {
            Operation::WriteText {
                path,
                text,
                expected_sha256,
            } => {
                let review = self
                    .run(Operation::PreviewWrite {
                        path: path.clone(),
                        text: text.clone(),
                        expected_sha256: expected_sha256.clone(),
                    })
                    .await?;
                let before = serde_json::from_value(review["before"].clone())
                    .map_err(|_| problem("sandbox_invalid_response", "Invalid file preview."))?;
                ApprovalAction::FileEdit {
                    workspace,
                    path,
                    before,
                    after: text,
                    expected_sha256,
                }
            }
            Operation::RunShell {
                command,
                cwd,
                timeout_seconds,
            } => {
                self.run(Operation::PreviewShell {
                    command: command.clone(),
                    cwd: cwd.clone(),
                })
                .await?;
                ApprovalAction::ShellCommand {
                    workspace,
                    cwd,
                    destructive: adlamrub_contracts::destructive_command(&command),
                    command,
                    network: self.network.into(),
                    timeout_seconds: timeout_seconds.unwrap_or(DEFAULT_JOB_SECONDS),
                    input_files: vec![],
                }
            }
            Operation::CompileSavedRust(file) => {
                self.compiler_for(&file)?;
                ApprovalAction::ToolUse {
                    tool: "compile_saved_rust".into(),
                    arguments: serde_json::Map::from_iter([
                        ("file".into(), json!(file)),
                        ("environment".into(), json!("Disposable Linux container")),
                        ("network".into(), json!("none")),
                        ("timeout_seconds".into(), json!(MAX_JOB_SECONDS)),
                    ]),
                }
            }
            _ => {
                return Err(problem(
                    "approval_unavailable",
                    "This workspace action cannot be reviewed.",
                ));
            }
        };
        Ok(json!({"action":action,"binding":binding}))
    }

    pub(crate) async fn run(self: &Arc<Self>, operation: Operation) -> Result<Value> {
        let runner = self.clone();
        let (response, receiver) = oneshot::channel();
        tokio::spawn(async move {
            let mut response = response;
            let result = runner.execute(operation, &mut response).await;
            let _ = response.send(result);
        });
        receiver
            .await
            .map_err(|_| problem("sandbox_unavailable", "The sandbox job stopped."))?
    }

    async fn execute(
        &self,
        operation: Operation,
        response: &mut oneshot::Sender<Result<Value>>,
    ) -> Result<Value> {
        let shell = matches!(&operation, Operation::RunShell { .. });
        let seconds = match &operation {
            Operation::RunShell {
                timeout_seconds: Some(seconds),
                ..
            } => *seconds,
            Operation::CompileSavedRust(_) => MAX_JOB_SECONDS,
            _ => DEFAULT_JOB_SECONDS,
        };
        if !(1..=MAX_JOB_SECONDS).contains(&seconds) {
            return Err(problem(
                "invalid_timeout",
                "Use a sandbox deadline from 1 to 20 seconds.",
            ));
        }
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let _active = tokio::select! {
            biased;
            _ = response.closed() => return Err(cancelled()),
            lock = timeout_at(deadline, self.active.lock()) => lock.map_err(|_| deadline_exceeded())?,
        };

        let name = format!("adlamrub-job-{}", Uuid::new_v4().simple());
        let result = self
            .create_and_start(&name, deadline, seconds, shell, operation, response)
            .await;
        // The supervisor owns cleanup even if the HTTP request is dropped.
        let _ = timeout(CLEANUP_TIMEOUT, docker().args(["rm", "-f", &name]).output()).await;
        result
    }

    async fn create_and_start(
        &self,
        name: &str,
        deadline: Instant,
        seconds: u64,
        shell: bool,
        operation: Operation,
        response: &mut oneshot::Sender<Result<Value>>,
    ) -> Result<Value> {
        let network = if shell { self.network } else { "none" };
        let watchdog = format!("{seconds}s");
        let mut mount = self.mount.clone();
        if !matches!(operation, Operation::WriteText { .. }) {
            mount.push_str(",readonly");
        }
        let mut create = docker();
        create.args([
            "create",
            "--rm",
            "-i",
            "--init",
            "--pull=never",
            "--name",
            name,
            "--network",
            network,
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges:true",
            "--pids-limit=64",
            "--memory=256m",
            "--memory-swap=256m",
            "--cpus=1",
            "--tmpfs=/tmp:rw,nosuid,nodev,noexec,size=32m",
            "--log-driver=none",
            "--user",
            &self.user,
        ]);
        let compiled = matches!(&operation, Operation::CompileSavedRust(_));
        let input = if let Operation::CompileSavedRust(file) = &operation {
            create.args([
                "--workdir",
                "/tmp",
                "--entrypoint",
                "/usr/bin/timeout",
                self.compiler_for(file)?,
                "--kill-after=1s",
                &watchdog,
                "/usr/local/cargo/bin/rustc",
                "--edition=2024",
                "--crate-name=desktop_program",
                "--color=never",
                "-o",
                "/tmp/program",
                "-",
            ]);
            file.text.as_bytes().to_vec()
        } else {
            create.args([
                "--mount",
                &mount,
                "--workdir",
                WORKSPACE,
                "--entrypoint",
                "/usr/bin/timeout",
                &self.image,
                "--kill-after=1s",
                &watchdog,
                "/usr/local/bin/adlamrub-sandbox",
                "operation",
            ]);
            serde_json::to_vec(&operation)
                .map_err(|_| problem("sandbox_invalid_request", "Invalid workspace request."))?
        };
        // Let creation settle before reacting to a caller disconnect, so cleanup owns the ID.
        let created = timeout_at(deadline, create.output())
            .await
            .map_err(|_| deadline_exceeded())?
            .map_err(docker_error)?;
        if !created.status.success() {
            return Err(docker_error(io::Error::other("container creation failed")));
        }

        let output_limit = operation.output_limit();
        tokio::select! {
            biased;
            _ = response.closed() => Err(cancelled()),
            result = timeout_at(deadline, attach(name, input, shell || compiled, output_limit)) => result.map_err(|_| deadline_exceeded())?,
        }
    }

    fn compiler_for(&self, file: &ClientFile) -> Result<&str> {
        if !file.valid() || !file.name.to_ascii_lowercase().ends_with(".rs") {
            return Err(problem(
                "invalid_rust_source",
                "Supply a saved UTF-8 Rust source file.",
            ));
        }
        self.compiler.as_deref().ok_or_else(|| {
            problem(
                "compiler_unavailable",
                "The sandbox does not have a Rust compiler.",
            )
        })
    }
}

async fn image_id(
    image: &str,
) -> std::result::Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let lookup = timeout(
        Duration::from_secs(5),
        docker()
            .args(["image", "inspect", "--format", "{{.Id}}", "--", image])
            .output(),
    )
    .await??;
    let id = String::from_utf8(lookup.stdout)?.trim().to_owned();
    if !lookup.status.success()
        || !id.strip_prefix("sha256:").is_some_and(|hash| {
            hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return Err("the configured sandbox image must be present on the Docker host".into());
    }
    Ok(id)
}

async fn attach(name: &str, input: Vec<u8>, shell: bool, max_output: usize) -> Result<Value> {
    let mut child = docker()
        .args(["start", "--attach", "--interactive", name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(docker_error)?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let write = async {
        let result = stdin.write_all(&input).await;
        drop(stdin);
        match result {
            Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(docker_error(error)),
            _ => Ok(()),
        }
    };
    let wait = async { child.wait().await.map_err(docker_error) };
    let (status, stdout, stderr, _) = tokio::try_join!(
        wait,
        read_output(stdout, if shell { MAX_SHELL_STREAM } else { max_output }),
        read_output(stderr, MAX_SHELL_STREAM),
        write,
    )?;
    if shell {
        let output = json!({
            "exit_code":status.code(),
            "stdout":String::from_utf8_lossy(&stdout),
            "stderr":String::from_utf8_lossy(&stderr),
        });
        if serde_json::to_vec(&output)
            .expect("shell result serializes")
            .len()
            > MAX_TOOL_OUTPUT
        {
            return Err(output_limit());
        }
        return Ok(output);
    }
    if !status.success() {
        return Err(problem(
            "sandbox_unavailable",
            "The workspace operation stopped.",
        ));
    }
    serde_json::from_slice::<Result<Value>>(&stdout).map_err(|_| {
        problem(
            "sandbox_invalid_response",
            "The workspace operation returned an invalid result.",
        )
    })?
}

async fn read_output(stream: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    stream
        .take(limit as u64 + 1)
        .read_to_end(&mut output)
        .await
        .map_err(docker_error)?;
    if output.len() > limit {
        return Err(output_limit());
    }
    Ok(output)
}

fn docker() -> Command {
    let mut command = Command::new("docker");
    command.kill_on_drop(true);
    command
}

fn docker_error(error: io::Error) -> Problem {
    eprintln!("sandbox Docker operation failed: {error}");
    problem(
        "sandbox_unavailable",
        "The sandbox could not start or read its container.",
    )
}

fn deadline_exceeded() -> Problem {
    problem(
        "sandbox_timeout",
        "The sandbox command exceeded its deadline.",
    )
}

fn output_limit() -> Problem {
    problem(
        "sandbox_output_limit",
        "The sandbox operation exceeded its output limit.",
    )
}

fn cancelled() -> Problem {
    problem("sandbox_cancelled", "The sandbox request was cancelled.")
}
