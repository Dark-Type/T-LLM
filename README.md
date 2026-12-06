# бурмалда

Rust agent service and API v1 for the macOS, Linux, Windows, and Android clients, plus Telegram and CLI adapters.

- [OpenAPI 3.1 contract](contracts/openapi.yaml) for all client implementations.
- [Rust request and response types](crates/burmalda-contracts/src/lib.rs) for clients written in Rust.
- [Client and runtime contracts](contracts/runtime-v1.md) for run ordering, retries, adapter boundaries, and work that can happen in parallel.

This slice implements the agent loop, native function calling, the LiteLLM adapter, MCP tool discovery and calls over Streamable HTTP, the `clock_utc` tool, and a persistent session history and run queue in SQLite. Before the model loop, older completed turns that exceed the history window or prompt budget are summarized through LiteLLM. SQLite preserves both the session summary and the original runs. If compaction fails, the worker uses the recent history that fits and retries compaction on a later run. When an embedding alias is configured, the worker incrementally indexes compacted turns and retrieves relevant excerpts from the same session.

## Host on a VPS

Use the [Docker Compose deployment](deploy/README.md) to run Caddy, the Rust agent, LiteLLM, and PostgreSQL. Clients connect to one HTTPS URL with the owner token. LiteLLM uses a server-side OpenAI Platform project key and gives the Rust service its own budgeted inference key.

## Run locally

Use Rust 1.90+ with a C toolchain for bundled SQLite. Point the service at an existing LiteLLM Proxy and select a deployment alias that supports native function calling and `max_completion_tokens`. Use a LiteLLM key with the budget and routing configured for this assistant. [LiteLLM Proxy quickstart](https://docs.litellm.ai/docs/proxy/quick_start)

```sh
export BURMALDA_API_TOKEN="$(openssl rand -hex 32)"
export BURMALDA_GATEWAY_URL="http://127.0.0.1:4000/v1"
export BURMALDA_GATEWAY_KEY="your-litellm-virtual-key"
export BURMALDA_MODEL="your-tool-capable-deployment-alias"
cargo run --locked -p burmalda-agent
```

Set the same variables with `$env:VARIABLE = 'value'` on PowerShell. Reuse your owner token across clients. The HTTP bind defaults to `127.0.0.1:8080`. For a physical Android device or remote desktop, connect through a reachable HTTPS endpoint in front of the service.

| Optional variable | Default | Meaning |
| --- | --- | --- |
| `BURMALDA_BIND` | `127.0.0.1:8080` | Agent API address |
| `BURMALDA_DB` | `burmalda.sqlite3` | Persistent SQLite database. Use one service process per database. |
| `BURMALDA_PROMPT_BYTES` | `65536` | Serialized history and tool-schema budget. Select it for the model's context size. |
| `BURMALDA_MAX_OUTPUT_TOKENS` | `2048` | Maximum output tokens requested per model completion |
| `BURMALDA_EMBEDDING_MODEL` | Unset | LiteLLM alias for `/embeddings`. The gateway key must authorize this alias. Unset the variable to disable vector memory. |
| `BURMALDA_MCP_SERVERS` | `[]` | Array of server configurations with an explicit tool allowlist |
| `BURMALDA_WORKSPACE_ROOT` | Unset | Server-side directory exposed through the workspace tools. Set it before starting the agent. |
| `BURMALDA_LINUX_SHELL_IMAGE` | Unset | Trusted local image for the opt-in Linux shell. The agent process must be able to run the Docker CLI against a Linux engine. |
| `BURMALDA_WINDOWS_SHELL_IMAGE` | Unset | Trusted local image containing native PowerShell 7 at `C:\Program Files\powershell\pwsh.exe` and Windows `tar.exe`. Requires a Windows Docker engine with Hyper-V isolation. |
| `BURMALDA_WINDOWS_DOCKER_ENDPOINT` | Active Docker context | Optional local endpoint for a separate Windows engine. |

With a workspace root set, `workspace_tree` lists workspace-relative paths and entry kinds to a requested depth (1–5). Large listings report `truncated`; the model can query a subdirectory for more detail. `workspace_read` reads UTF-8 text in pages of up to 2 KiB. Pass its `next_offset` as `offset` to continue. `workspace_edit` atomically replaces one exact, unique `old_text` fragment with `new_text` in an existing writable UTF-8 file up to 1 MiB. All workspace tools use forward slashes and paths relative to the configured root.

The root `AGENTS.md` is loaded at the start of each run. Call `workspace_instructions` with a target file or directory to load its applicable files in root-to-target order. The closest file wins conflicts. Before editing, load instructions for the exact target file. The agent reuses the delivered revision in subsequent tool rounds, and `workspace_edit` also accepts an explicit `instructions_revision`. The tool asks for a fresh revision if the guidance changes. The serialized instruction chain has a 12 KiB limit.

Place skills at `.agents/skills/<name>/SKILL.md` under the workspace root. At the start of each run the agent discovers valid `name` and `description` fields from YAML frontmatter. The declared name must match the directory name. `workspace_skill_activate` loads the Markdown instructions and returns the workspace-relative skill directory. Use `workspace_read` with the skill name in `skill` and the referenced path relative to the skill directory. Skill metadata does not grant tool permissions.

Discovery scans up to 128 directory entries, reads up to 8 KiB of frontmatter per skill, and limits the serialized catalog to 12 KiB. Activation accepts a serialized result up to 12 KiB. For longer material, use files in `references/`. [Agent Skills specification](https://agentskills.io/specification)

For example, register an MCP server using the following value for `BURMALDA_MCP_SERVERS`. Each entry can also include a `bearer_token`.

```json
[{"id":"demo","url":"http://127.0.0.1:8765/mcp","tools":["lookup"]}]
```

From a separate shell with the same owner token, submit and poll a turn. The example uses `jq` to read IDs from the responses.

```sh
api=http://127.0.0.1:8080/v1
auth="Authorization: Bearer $BURMALDA_API_TOKEN"

session_id=$(curl -fsS -X POST "$api/sessions" -H "$auth" \
  -H 'Content-Type: application/json' -H 'Idempotency-Key: demo-session-1' \
  -d '{"title":"Shared demo"}' | jq -r .id)

run_id=$(curl -fsS -X POST "$api/sessions/$session_id/runs" -H "$auth" \
  -H 'Content-Type: application/json' -H 'Idempotency-Key: demo-turn-1' \
  -d '{"input":"Use clock_utc and tell me the current time.","channel":"cli"}' | jq -r .id)

curl -fsS "$api/runs/$run_id" -H "$auth"
```

Poll the last URL until the run is terminal. Reuse a key when retrying the same submission and generate a fresh key for each new turn.

```sh
cargo test --locked --workspace
```

### Run the isolated Linux shell

On Windows, start Docker Desktop with the WSL 2 backend in Linux container mode. A separate Ubuntu distribution is optional. On macOS, Docker Desktop also provides a Linux engine. A native Linux Docker Engine works if cgroup memory, swap, CPU and PID limits are available. [Docker Desktop WSL 2 setup](https://docs.docker.com/desktop/features/wsl/)

```powershell
docker info --format '{{.OSType}}'
docker pull debian:bookworm-slim
$env:BURMALDA_LINUX_SHELL_IMAGE = 'debian:bookworm-slim'
$env:BURMALDA_WORKSPACE_ROOT = (Get-Location).Path
cargo run --locked -p burmalda-agent
```

Set the usual agent and gateway variables before starting the service. When enabled, `linux_shell` accepts a POSIX shell script, an optional list of exact workspace-relative input files, and a timeout from 1 to 20 seconds. Input files are copied to a fresh container's working directory, with a combined limit of 1 MiB. The container runs as UID 65534 with a read-only root filesystem, bounded temporary storage, no external network, no host mounts, and CPU, memory and process limits. Changes to copies are discarded. Use workspace tools for persistent file changes.

At startup the runner pins the local Docker socket and image ID and checks that Docker supports seccomp and the resource limits. It uses a preloaded image with POSIX shell and GNU tar, base64 and timeout. It performs no automatic pulls. A completed command returns stdout, stderr, exit code and truncation flags. On timeout, it reports `timed_out` and discards partial output. The runner forcibly removes the container after completion, cancellation or failure. After an interrupted service, inspect any remaining containers with `docker container ls -a --filter label=io.burmalda.sandbox=true`. A second watchdog inside the container covers ordinary interruptions of the runner.

With the test image available locally, run the opt-in engine test separately.

```powershell
cargo test --locked -p burmalda-agent --test integration linux_shell_isolates_commands_and_cleans_up_containers -- --ignored
```

### Run native PowerShell 7 in a Windows container

This tool requires a Windows container engine with Hyper-V isolation. Docker Desktop's per-user installation supports Linux containers only. Use an existing Windows engine on the Windows host. For Docker Desktop, Windows container support requires an all-users installation and the appropriate Windows features. [Docker Desktop Windows permissions](https://docs.docker.com/desktop/setup/install/windows-permission-requirements/) · [Hyper-V isolation](https://learn.microsoft.com/en-us/virtualization/windowscontainers/manage-containers/hyperv-container)

```powershell
docker info --format '{{.OSType}}'
docker pull mcr.microsoft.com/dotnet/sdk:10.0-windowsservercore-ltsc2025
$env:BURMALDA_WINDOWS_SHELL_IMAGE = 'mcr.microsoft.com/dotnet/sdk:10.0-windowsservercore-ltsc2025'
cargo test --locked -p burmalda-agent --test integration windows_powershell_isolates_commands_and_cleans_up_containers -- --ignored
```

The engine must report `windows`. The `powershell` tool uses the same file snapshot and output limits as `linux_shell`. It defaults to a 60-second timeout to allow for Windows container startup, with a 120-second maximum. Before start, the runner verifies Hyper-V isolation, disabled networking, CPU, memory and disk limits, and the absence of shared folders. The engine executes scripts under `ContainerUser` and the runner removes the container after execution, timeout or cancellation.

If Windows is waiting for a restart after enabling Hyper-V or Containers, finish that restart before testing. A `sandbox_start_failed` result means the engine failed before the script ran. The underlying Docker error is recorded in the agent log.

### Test memory and Workspace with local Ollama models

With Ollama running and LiteLLM Proxy installed, start the loopback test gateway in PowerShell. Use an installed tool-capable Ollama model.

```powershell
ollama pull all-minilm
$env:BURMALDA_OLLAMA_CHAT_MODEL = 'ollama_chat/huihui_ai/qwen2.5-abliterate:latest'
$env:LITELLM_MASTER_KEY = 'sk-' + [guid]::NewGuid().ToString('N') + [guid]::NewGuid().ToString('N')
litellm --config deploy/litellm.ollama.yaml --host 127.0.0.1 --port 14111
```

Run the opt-in compaction, vector recall and Workspace skill tests in a second shell. The Workspace test checks the actual file after the model activates a skill, reads its resources, and uses the scoped edit tool.

```powershell
$env:BURMALDA_TEST_GATEWAY_URL = 'http://127.0.0.1:14111/v1'
$env:BURMALDA_TEST_GATEWAY_KEY = '<same local LiteLLM master key>'
$env:BURMALDA_TEST_MODEL = 'burmalda-local-chat'
$env:BURMALDA_TEST_EMBEDDING_MODEL = 'burmalda-local-embedding'
cargo test --locked -p burmalda-agent --test integration local_model_ -- --ignored --test-threads=1
```
