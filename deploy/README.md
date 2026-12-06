# Deploy from Docker Compose

When upgrading an existing deployment, keep its Compose project name with
`docker compose --project-name PROJECT` so it continues to use the same chat
and gateway volumes. Get PROJECT from the running agent container's
`com.docker.compose.project` label. The renamed settings use the
`ADLAMRUB_` prefix. Existing desktop clients can continue to use the v1 API
while you roll out the rebuilt clients.

The default stack uses a private Ollama container with **Qwen3 4B Instruct** for chat and **Qwen3 Embedding 0.6B** for memory. Both local and hosted clients use the same v1 API. The Rust agent calls LiteLLM under `adlamrub-chat` and `adlamrub-embedding`. Ollama stores the models in a named volume and has no published port. PostgreSQL stores LiteLLM keys and usage records, while SQLite keeps sessions, transcripts, summaries, the memory index, and queued runs. [Qwen3 4B Instruct](https://ollama.com/library/qwen3:4b-instruct), [Qwen3 Embedding](https://ollama.com/library/qwen3-embedding:0.6b), [LiteLLM with Ollama](https://docs.litellm.ai/docs/providers/ollama)

## Start locally

Install Docker Engine or Docker Desktop with Compose v2.24.4 or later. From the project root, create a private environment file.

```sh
(umask 077 && cp .env.example .env)
```

Set `ADLAMRUB_DOMAIN=localhost` for local development. Generate a separate value with `openssl rand -hex 32` for each of the following credentials.

| Variable | Format and scope |
| --- | --- |
| `ADLAMRUB_API_TOKEN` | Random hex. The clients use it to authorize calls to the Rust API. |
| `POSTGRES_PASSWORD` | Random hex. Shared by PostgreSQL and LiteLLM. |
| `LITELLM_MASTER_KEY` and `LITELLM_SALT_KEY` | Separate random hex values, each prefixed with `sk-`. Used inside LiteLLM. |

Start the model and gateway, provision an inference key, and build the backend.

```sh
docker compose --parallel 1 up -d --wait litellm
./deploy/create-gateway-key.sh
docker compose up -d --build --wait agent
python3 deploy/smoke-clock.py --runs 2
```

The first startup downloads about 3.1 GB of model weights, including 639 MB for the embedding model. The initialization service reuses models already in the volume. Set `ADLAMRUB_OLLAMA_MODEL` to select another chat tag. `ADLAMRUB_OLLAMA_EMBEDDING_MODEL` configures the embedding tag and the model ID stored in SQLite. [Qwen3 model tags](https://ollama.com/library/qwen3/tags), [Embedding model size](https://ollama.com/library/qwen3-embedding:0.6b)

On an existing deployment, rerun `./deploy/create-gateway-key.sh` after starting the updated LiteLLM service. It grants the existing key access to the embeddings alias and keeps its budget. The clock smoke script verifies one successful `clock_utc` tool call per run and prints end-to-end time, gateway timings, and Docker cgroup peak memory. Each run uses a fresh session. The first run can include model loading, and the memory peaks include each container's cached memory. [Ollama Docker](https://docs.ollama.com/docker), [LiteLLM virtual keys](https://docs.litellm.ai/docs/proxy/virtual_keys)

For a client connecting over HTTPS on the same computer, start Caddy with `docker compose up -d --build --wait caddy`. Its host ports bind to loopback by default. Copy the local development CA with `docker compose cp caddy:/data/caddy/pki/authorities/local/root.crt ./caddy-local-root.crt` and trust it on the client. Use a real DNS name for remote clients. The clock smoke script uses the private agent endpoint from inside Docker and works with or without Caddy.

Use `compose.integrations.yaml` to add the private SearXNG service and configure the server-side reminder, calendar, and GitHub tools. [Integration setup](integrations.md)

Use `compose.observability.yaml` to enable Jaeger and the loopback LiteLLM Admin UI. Both the agent and LiteLLM export to the same private OTLP receiver. [Observability and VPS demo](demo.md)

## Run the same stack on a VPS

### Certbot and the low-memory OpenAI profile

On a fresh VPS, run the base Compose file with `compose.vps.yaml`. It starts the agent, LiteLLM, and PostgreSQL without publishing container ports. Host Nginx reaches the agent at `172.30.254.2:8080` on the internal Docker bridge, so reserve `172.30.254.0/29` for that bridge. Hosts without room for Ollama can use GPT-6 Luna for native tool calling and `text-embedding-3-small` for memory, both through LiteLLM. This profile uses a new embedding model ID for new vectors.

Create a private `.env` with `ADLAMRUB_API_TOKEN`, `POSTGRES_PASSWORD`, `LITELLM_MASTER_KEY`, `LITELLM_SALT_KEY`, and `ADLAMRUB_DOMAIN`. Use independent random values for the secrets. Put a dedicated OpenAI Platform project key on a single `OPENAI_API_KEY=…` line in the mode-0600 `.env.openai` file. The gateway can start before you add the key. After saving it, recreate the gateway to load the new environment.

```sh
docker compose -f compose.yaml -f compose.vps.yaml up -d --wait litellm
sh deploy/create-gateway-key.sh --vps 45
docker compose -f compose.yaml -f compose.vps.yaml up -d --build --wait agent
docker compose -f compose.yaml -f compose.vps.yaml up -d --wait --force-recreate litellm
COMPOSE_FILE=compose.yaml:compose.vps.yaml python3 deploy/smoke-clock.py --runs 1
```

The example inference key is limited to the two aliases, $45 per 30 days, 20 requests per minute, and 35,000 tokens per minute. Chat requests use up to 1,024 generated tokens and a 16 KiB application prompt budget. LiteLLM tracks the spend on the inference key. Calls made with the OpenAI project key elsewhere count against the provider account separately. Eligible ChatGPT Pro accounts can claim API credits in a linked API organization. Create the project key in that organization. [OpenAI API credit eligibility](https://help.openai.com/en/articles/20001626-api-credits-benefit-for-eligible-chatgpt-subscriptions)

Point the domain's A record at the VPS and open ports 80 and 443. Install the Nginx HTTP template in `/etc/nginx/sites-available/` after replacing `__ADLAMRUB_NAMES__` with the approved domain and, if needed, the VPS IP. Enable it and create `/var/www/adlamrub-acme/.well-known/acme-challenge/` with world-traversable directories. Install Certbot at `/opt/adlamrub-certbot/venv/bin/certbot`, then run `sh deploy/enable-vps-tls.sh your.domain` as root. For a temporary IP certificate, pass `--ip` and the IPv4 address. Schedule `certbot renew` twice daily with a deploy hook that tests and reloads Nginx. [Certbot IP certificates](https://letsencrypt.org/2026/03/11/shorter-certs-certbot)

### Caddy and local inference

Complete the [security release checks](security.md) before exposing the service or adding personal data. For public HTTPS, set `ADLAMRUB_DOMAIN` to the VPS DNS hostname, set `ADLAMRUB_CADDY_BIND_IP` to the intended host interface address, and allow inbound TCP 80 and 443. Caddy obtains and renews the certificate. Clients use the HTTPS origin and the owner token. [API v1 contract](../contracts/openapi.yaml), [Caddy automatic HTTPS](https://caddyserver.com/docs/automatic-https)

Repeat the smoke command on the VPS to budget RAM and latency for that machine. The Ollama defaults are one loaded model, one concurrent request, and a 4,096-token context. `ADLAMRUB_OLLAMA_CONTEXT_LENGTH` changes the model context. The free profile allows 180 seconds per inference call in LiteLLM and 210 seconds in the Rust service to accommodate CPU cold starts. Tune the agent's serialized prompt and output limits with `ADLAMRUB_PROMPT_BYTES` and `ADLAMRUB_MAX_OUTPUT_TOKENS`.

### Ollama on another machine

Install Ollama on the team machine and pull `qwen3:4b-instruct` and `qwen3-embedding:0.6b` there. Make it reachable only over your private network or tunnel. Configure the context with `OLLAMA_CONTEXT_LENGTH` on the external host. Set `ADLAMRUB_EXTERNAL_OLLAMA_URL` in `.env` to the private origin, such as `http://10.0.0.8:11434`.

```sh
docker compose stop ollama-init ollama
export COMPOSE_FILE=compose.yaml:compose.external-ollama.yaml
docker compose --parallel 1 up -d --wait litellm
./deploy/create-gateway-key.sh
docker compose up -d --build --wait
python3 deploy/smoke-clock.py --runs 2
```

The benchmark still measures API latency from the VPS. Measure Ollama memory separately on the machine running it.

### Opt in to OpenAI later

If paid API use is approved, set `OPENAI_API_KEY` in `.env`. The optional `ADLAMRUB_OPENAI_MODEL` selects the chat deployment and defaults to `openai/gpt-5.4-mini`. The override keeps Ollama running for embeddings, so the same memory index is available to the new chat model. It uses a separate inference key with a spending cap. Replace `10` below with the desired USD budget per 30-day period. The same key and budget are reused on subsequent starts. [OpenAI API quickstart](https://developers.openai.com/api/docs/quickstart), [LiteLLM virtual keys](https://docs.litellm.ai/docs/proxy/virtual_keys)

```sh
export COMPOSE_FILE=compose.yaml:compose.openai.yaml
docker compose --parallel 1 up -d --wait litellm
./deploy/create-gateway-key.sh --openai 10
docker compose up -d --build --wait
```

To return to the default stack, unset `COMPOSE_FILE` and repeat the local startup commands. Keep the PostgreSQL volume and the private environment files together when backing up keys. Use a consistent SQLite backup or stop the agent before taking a filesystem snapshot of its data.

## Workspace sandbox

### Native workspace and Windows PowerShell

Run the Rust backend on loopback and set `ADLAMRUB_WORKSPACE_ROOT` to a dedicated directory on that host. The native workspace follows `AGENTS.md`, exposes skill metadata, and checks the file hash again after edit approval. Select one of `ADLAMRUB_WORKSPACE_ROOT`, `ADLAMRUB_SANDBOX_MCP_URL`, or `ADLAMRUB_LOCAL_WORKSPACE_IMAGE`. To create a file on a desktop connected to a hosted backend, use the [client file review](clients.md#save-a-file-on-the-desktop-device).

For POSIX shell jobs, set `ADLAMRUB_LINUX_SHELL_IMAGE` to a locally available Linux image with `sh`, `tar`, and `base64`. For PowerShell 7, use a Windows host with a Windows Docker engine and Hyper-V isolation. Set `ADLAMRUB_WINDOWS_SHELL_IMAGE` to a compatible local image with PowerShell 7 at `C:\Program Files\powershell\pwsh.exe`. Use `ADLAMRUB_WINDOWS_DOCKER_ENDPOINT` when targeting a specific local named pipe. Set `ADLAMRUB_TOOL_TIMEOUT_SECONDS` high enough for container startup and cleanup. Shell jobs ask for approval of the command and any input files, then copy the selected files into a network-disabled disposable container.

### Local folder reads and Linux runner

For a native macOS or Linux backend listening on loopback, the local folder reader can ask for the folder named in a message. Build the sandbox image, then set these variables in the backend's environment.

```sh
docker build -f deploy/Dockerfile.sandbox -t adlamrub-sandbox:local .
export ADLAMRUB_LOCAL_WORKSPACE_IMAGE=adlamrub-sandbox:local
export ADLAMRUB_SANDBOX_UID="$(id -u)"
export ADLAMRUB_SANDBOX_GID="$(id -g)"
```

Ask "Which files are on my Desktop?" The approval card shows the full path. After approval, reads run in Docker with a read-only mount of that folder and networking disabled. The next request needs its own approval. Use this mode with the native backend and containers on the same Docker host.

Ask "Run pwd in the sandbox" to propose a Bash command. Each local command starts in an empty temporary directory with networking disabled and no host folder mounts. Review the exact command before approving. Commands flagged as destructive, including recognizable `rm` and `git clean` commands, require a separate acknowledgement. The textual flag can miss indirect changes, so the sandbox and exact approval apply to every command.

### Fixed workspace for file edits and shell commands

Enable the sandbox by adding `compose.sandbox.yaml` to your Compose files. Create a dedicated working copy for the agent, and set the following variables in `.env`.

| Variable | Value |
| --- | --- |
| `ADLAMRUB_SANDBOX_WORKSPACE` | Absolute path to the dedicated working directory on the Docker host. Each session on this deployment operates on that directory. |
| `ADLAMRUB_SANDBOX_UID`, `ADLAMRUB_SANDBOX_GID` | Non-root numeric IDs with write access to that directory. Use `id -u` and `id -g` if your current user owns it. |
| `ADLAMRUB_SANDBOX_TOKEN` | A separate secret generated with `openssl rand -hex 32` for the private agent-to-runner connection. |
| `ADLAMRUB_SANDBOX_NETWORK` | Defaults to `none`. Set it to `bridge` to grant shell jobs network access explicitly. Filesystem jobs always run with networking disabled. |
| `ADLAMRUB_DOCKER_SOCKET` | Optional host socket path. Defaults to `/var/run/docker.sock`. |

Start the stack by following the existing LiteLLM and key setup steps, then start the agent with the sandbox override.

```sh
export COMPOSE_FILE=compose.yaml:compose.sandbox.yaml
docker compose --parallel 1 up -d --wait litellm
./deploy/create-gateway-key.sh
docker compose --parallel 1 up -d --build --wait agent
```

The sandbox launcher holds Docker daemon access. Use a dedicated workspace containing only files the assistant can read or edit. All jobs except `write_text` mount that workspace read-only, including shell jobs. Shell jobs can use a small temporary filesystem. Use checks that can run without writing build artifacts into the workspace. Job containers run as a non-root user and receive neither the socket nor service credentials. Jobs are serialized, with bounds on CPU, memory, processes, and output. The default deadline is 10 seconds and the shell limit is 20 seconds. [Sandbox trust boundary](security.md#deployment-checks), [Docker bind mounts](https://docs.docker.com/engine/storage/bind-mounts/)

On macOS and Windows, Docker Desktop can host the same Linux runner. Clients on those platforms and Android can also use a runner hosted on the Linux VPS. This runner executes Bash inside Linux.

Set `ADLAMRUB_SANDBOX_RUST_IMAGE` to the local `rust:1.98.0-bookworm` image to enable approved compilation of a Rust file saved through the chat. Pull the image before starting the runner. The compiler receives the exact saved source from that chat and runs in a disposable Linux container with networking disabled. The chat reports compiler diagnostics. The binary is discarded with the container. Desktop changes made after the save require a new source snapshot.

## Test fixtures

`cargo test --locked --workspace` exercises the Rust worker with an HTTP gateway fixture. The restart test verifies recall after the original turn leaves the prompt, including cross-session recall with a new chat model. CI also runs the real Rust agent and LiteLLM with `tests/compose.fixture.yaml`, which provides deterministic Ollama chat and embedding responses without downloading models or using a provider key.

The sandbox smoke test drives the v1 agent API with a scripted model and starts real Docker job containers. It uses a disposable workspace to verify nested instructions, skill activation, a checked edit, Bash tests, path rejection, and deadline and output enforcement.

```sh
cargo build --locked -p adlamrub-agent
docker build -f deploy/Dockerfile.sandbox -t adlamrub-sandbox:local .
python3 tests/sandbox_smoke.py
```
