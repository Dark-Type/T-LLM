# adlamrub

Rust agent service and API v1 for the macOS, Linux, Windows, and Android clients, plus Telegram and CLI adapters.

- [OpenAPI 3.1 contract](contracts/openapi.yaml) for all client implementations.
- [Rust request and response types](crates/adlamrub-contracts/src/lib.rs) for clients written in Rust.
- [Client and runtime contracts](contracts/runtime-v1.md) for run ordering, retries, adapter boundaries, and work that can happen in parallel.

This slice implements the agent loop, native function calling, the LiteLLM adapter, MCP tool discovery and calls over Streamable HTTP, the `clock_utc` tool, and a persistent session history and run queue in SQLite. The agent summarizes older turns and retrieves relevant owner messages with vector search. The optional Docker workspace runner supplies sandboxed file and Bash tools.

The Rust CLI, owner-only Telegram bot, and Tauri GUI use the same server sessions and run queue. A chat can request an exact file save on the device running the desktop app, including when the backend is hosted. The GUI targets macOS, Linux, Windows, and Android. [Client setup and smoke tests](deploy/clients.md)

The integration tools use private SearXNG search, scheduled Telegram reminders, Google Calendar, external iCalendar feeds, and GitHub REST lookups. [Integration setup and verification](deploy/integrations.md)

The observability profile exports run, queue, model, and tool spans to Jaeger. LiteLLM provides the matching token and spend records. [Observability and VPS demo](deploy/demo.md)

## Host on a VPS

Use the [Docker Compose deployment](deploy/README.md) to run the Rust agent, LiteLLM, and Qwen3 4B Instruct in Ollama. The default stack uses local inference. The guide includes a local tool smoke test, VPS instructions, and optional OpenAI and workspace sandbox profiles.

## Run locally

Use Rust 1.90+ with a C toolchain for bundled SQLite. Point the service at an existing LiteLLM Proxy and select a deployment alias that supports native function calling and `max_completion_tokens`. Use a LiteLLM key with the budget and routing configured for this assistant. [LiteLLM Proxy quickstart](https://docs.litellm.ai/docs/proxy/quick_start)

```sh
export ADLAMRUB_API_TOKEN="$(openssl rand -hex 32)"
export ADLAMRUB_GATEWAY_URL="http://127.0.0.1:4000/v1"
export ADLAMRUB_GATEWAY_KEY="your-litellm-virtual-key"
export ADLAMRUB_MODEL="your-tool-capable-deployment-alias"
cargo run --locked -p adlamrub-agent
```

Set the same variables with `$env:VARIABLE = 'value'` on PowerShell. Reuse your owner token across clients. The HTTP bind defaults to `127.0.0.1:8080`. For a physical Android device or remote desktop, connect through a reachable HTTPS endpoint in front of the service.

| Optional variable | Default | Meaning |
| --- | --- | --- |
| `ADLAMRUB_BIND` | `127.0.0.1:8080` | Agent API address |
| `ADLAMRUB_DB` | `adlamrub.sqlite3` | Persistent SQLite database. Use one service process per database. |
| `ADLAMRUB_PROMPT_BYTES` | `65536` | Serialized history and tool-schema budget. Select it for the model's context size. |
| `ADLAMRUB_EMBEDDING_ALIAS` | Empty | LiteLLM embeddings alias for vector recall. Compose sets `adlamrub-embedding`. |
| `ADLAMRUB_EMBEDDING_MODEL_ID` | Required with an alias | Upstream embedding model ID stored with each vector. Compose uses `qwen3-embedding:0.6b`. |
| `ADLAMRUB_GATEWAY_TIMEOUT_SECONDS` | `60` | Per-request timeout for the gateway |
| `ADLAMRUB_TOOL_TIMEOUT_SECONDS` | `30` | Maximum wait for an individual tool call |
| `ADLAMRUB_RUN_TIMEOUT_SECONDS` | `900` | Run deadline from claim through discovery, model calls, and tools |
| `ADLAMRUB_MAX_OUTPUT_TOKENS` | `2048` | Maximum output tokens requested per model completion |
| `ADLAMRUB_MCP_SERVERS` | `[]` | Array of server configurations with an explicit tool allowlist |
| `ADLAMRUB_WORKSPACE_ROOT` | Unset | Dedicated writable workspace for a native loopback backend. |
| `ADLAMRUB_WINDOWS_SHELL_IMAGE` | Unset | Local Windows image for approved, isolated PowerShell 7 jobs. |
| `ADLAMRUB_LINUX_SHELL_IMAGE` | Unset | Local Linux image for approved POSIX shell jobs. |

For example, register an MCP server using the following value for `ADLAMRUB_MCP_SERVERS`. Each entry can also include a `bearer_token`. Grant `external-mcp` for a run to use its allowlisted tools. [Security audit and deployment checks](deploy/security.md)

```json
[{"id":"demo","url":"http://127.0.0.1:8765/mcp","tools":["lookup"]}]
```

From a separate shell with the same owner token, submit and poll a turn. The example uses `jq` to read IDs from the responses.

```sh
api=http://127.0.0.1:8080/v1
auth="Authorization: Bearer $ADLAMRUB_API_TOKEN"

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
