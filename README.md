# бурмалда

Rust agent service and API v1 for the macOS, Linux, Windows, and Android clients, plus Telegram and CLI adapters.

- [OpenAPI 3.1 contract](contracts/openapi.yaml) for all client implementations.
- [Rust request and response types](crates/burmalda-contracts/src/lib.rs) for clients written in Rust.
- [Client and runtime contracts](contracts/runtime-v1.md) for run ordering, retries, adapter boundaries, and work that can happen in parallel.

This slice implements the agent loop, native function calling, the LiteLLM adapter, MCP tool discovery and calls over Streamable HTTP, the `clock_utc` tool, and a persistent session history and run queue in SQLite. The context budget drops the oldest complete turns as needed. Client apps, summarizing compaction, vector memory, sandboxed file and shell tools, and the remaining harness integrations are future modules.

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
| `BURMALDA_MCP_SERVERS` | `[]` | Array of server configurations with an explicit tool allowlist |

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
