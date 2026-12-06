# бурмалда v1 contracts

The OpenAPI document defines the client wire format. The Rust DTOs mirror it. Keep v1 paths, field meanings, status values, and idempotency behavior stable. Clients should accept extra response fields and handle unfamiliar error codes as generic failures. Use a new major version for incompatible changes.

## Client contract

| Operation | Semantics |
| --- | --- |
| Create a session | `POST /v1/sessions` returns the durable session ID. The idempotency key is scoped to session creation. |
| Discover sessions | `GET /v1/sessions` lists shared sessions in creation order. |
| Submit a turn | `POST /v1/sessions/{session_id}/runs` returns HTTP 202, a run snapshot and a relative `Location`. The idempotency key is scoped to the session. |
| Read or resume | Use `GET /v1/sessions/{session_id}/runs` for history and `GET /v1/runs/{run_id}` for a pending run. Submit the next turn to the same session ID. |
| Cancel | `POST /v1/runs/{run_id}/cancel` cancels queued runs immediately. Running runs stop at a checkpoint, and tool effects already made persist. Terminal runs keep their current state. |

Use a unique key per logical submission, such as a UUID. Persist the key with the request until the client learns its ID. Reusing the same key and payload returns the same ID, including after a server restart. A changed title, input, or channel under the same key returns HTTP 409. Replays of run submissions return the current snapshot, which can already be terminal.

One owner bearer token grants access to the shared session list, history, and queue. Keep it in trusted client storage. The gateway and MCP credentials are server-side configuration. `channel` identifies the source of a turn and gives all clients the same access to that turn. A Telegram adapter should restrict incoming chats to the configured owner and map each user update to a stable idempotency key.

Display **бурмалда** visibly in the UI. Use `desktop` for macOS, Linux, and Windows, `android` for Android, `telegram` for the bot, and `cli` for the terminal. While a run is pending, poll its resource at roughly one-second intervals in the foreground and slow down on network errors. On foregrounding or reconnect, recover IDs from local state or session history. Render the answer for `succeeded`, the error for `failed`, and a cancelled state for `cancelled`. Session and run lists are in creation order. Follow each collection's `next_cursor` until it is null.

The team can share one GUI codebase with Tauri 2 for all four platforms. A shared UI can call the API through Tauri's Rust-backed HTTP plugin or a common Rust client using the DTO crate. Build and smoke-test on each target. The Android target needs the SDK, NDK, and its Rust target, while a Windows desktop build uses the platform's WebView2 and toolchain. Use a separately hosted agent service so a request keeps running when the Android app closes. [Tauri platform support](https://v2.tauri.app/), [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/), [Tauri HTTP plugin](https://v2.tauri.app/plugin/http-client/)

For the hosted deployment, each client uses the configured HTTPS origin and appends the versioned route. The Docker Compose stack fronts the Rust service with Caddy and keeps LiteLLM, its database, and the OpenAI project key on the server. Model selection happens behind the stable gateway alias `burmalda-chat`. [VPS deployment](../deploy/README.md)

## Worker contract

```text
queued -> running -> succeeded | failed
queued -> cancelled
running -> cancelling -> cancelled
```

The starter has one worker and claims runs in FIFO order. It commits a terminal answer before claiming the next run. On restart, queued runs are still eligible. An interrupted `running` or `cancelling` run becomes `failed` with code `interrupted`. An interrupted tool call can have completed externally. The same idempotency key still identifies its original run.

Before the first model round, the worker summarizes older successful question-answer pairs through the LLM gateway when the session history exceeds 50 pairs or the configured serialized prompt budget. The worker stores the rolling summary and its last covered run in SQLite. The prompt uses that summary and the recent pairs that fit. If summarization fails, the worker falls back to recent history and can retry on a subsequent run. The entire run list stays accessible through the API. An oversized active turn fails with `context_limit`. Tool calls and their results in the active turn stay paired. The limit is a byte estimate. The deployed model's actual token window and gateway settings control its maximum input.

With `BURMALDA_EMBEDDING_MODEL` configured, the worker attempts to index one pending compacted turn per request using the gateway's embeddings endpoint. It stores text fragments and normalized vectors in SQLite under the session and embedding model alias. It embeds the current request and uses exact cosine similarity to retrieve up to three excerpts. These share up to a quarter of the prompt budget and may be dropped to leave room for the active turn. An indexing failure leaves the pending turn eligible for retry and the existing index available for retrieval. If retrieval fails, the run can still use the rolling summary and recent history.

## Rust adapter contract

The implemented Rust interfaces are defined in [agent.rs](../crates/burmalda-agent/src/agent.rs). Each adapter receives an `Invocation` with the session and run IDs for scoping and correlation.

| Interface | Input and output |
| --- | --- |
| `ModelGateway::complete` | A role-tagged message history and function declarations in. A completion with text or native function calls out. The LiteLLM implementation posts to `{base}/chat/completions`, using the configured alias and key. |
| `ToolProvider::open` | Opens a run-scoped tool catalog and returns a `ToolSet`. Plug a workspace or integration catalog in here. |
| `ToolSet::specs` | Names, descriptions and JSON Schema object parameters. Names must be unique in the run catalog and match the gateway's function naming rules. |
| `ToolSet::call` | Receives the invocation, model call ID, registered tool name and parsed JSON argument object. Returns a JSON value or a stable `Problem`. Validate tool-specific arguments in the adapter. |
| `ToolSet::close` | Releases run-scoped resources after execution. Implementations should bound cleanup time. |

The loop replays the model's assistant tool-call message, then one tool message per call with the original `tool_call_id`. The tool message contains a JSON string with either `{"ok":true,"value":...}` or `{"ok":false,"error":{"code":"...","message":"..."}}`. Calls are sequential, with up to eight calls per model round, up to eight model rounds per run, and a 16 KiB serialized tool-result limit. Use the run and call IDs as deduplication keys when an integration supports them. The agent performs no automatic tool retries. The gateway may apply its own model routing and retry policy.

MCP uses JSON-RPC 2.0 over Streamable HTTP at revision `2025-11-25`, including initialization, paginated `tools/list`, and `tools/call`. The adapter accepts JSON and POST SSE responses, and forwards the negotiated session ID when one is issued. Configured server IDs and allowlisted tool names map to `mcp__<server>__<tool>`. Text and structured results are available to the model. MCP server setup and credentials are owned by the backend operator. [MCP lifecycle](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle), [MCP transports](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports), [MCP tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)

The service logs structured run and tool events. Gateway requests carry a W3C `traceparent` with a trace ID derived from the run UUID. Gateway responses log token counts and the LiteLLM call ID when reported. A LiteLLM budget refusal appears as a failed run with code `gateway_budget_exceeded`. The LiteLLM deployment owns authoritative routing, budgets and spend. An exported trace and spend dashboard still need harness wiring. [LiteLLM Proxy](https://docs.litellm.ai/docs/proxy/quick_start), [LiteLLM budget responses](https://docs.litellm.ai/docs/proxy/customer_portal/api_reference_guide)

## Parallel team work

| Workstream | Boundary and acceptance check |
| --- | --- |
| Tauri UI and Telegram or CLI | Use the OpenAPI contract for mocked development. Submit a run in one channel and reopen the session from another. For the assignment, demonstrate at least two channels including Telegram as the asynchronous messenger. |
| Workspace, skills and sandbox | `BURMALDA_WORKSPACE_ROOT` enables scoped tree, UTF-8 reads, exact replacements, inherited `AGENTS.md` guidance, and progressive `SKILL.md` loading from `.agents/skills`. `BURMALDA_LINUX_SHELL_IMAGE` enables the Docker-backed Linux shell. `BURMALDA_WINDOWS_SHELL_IMAGE` enables native PowerShell 7 through a Windows Docker engine that supports Hyper-V isolation. Both shells receive copies of selected workspace files in disposable storage. Native macOS command execution needs an isolated macOS runner if added. Runner OS and client OS are independent. [AGENTS.md](https://agents.md/), [Agent Skills specification](https://agentskills.io/specification) |
| Integrations | Register web search, reminders, personal calendar, read-only external calendar and GitHub as tool providers or allowlisted MCP tools. The reminder scheduler and channel delivery run server-side so reminders can fire while a client is offline. |
| Observability | Join agent events to gateway activity with the run correlation ID, export traces, and display spend from gateway accounting. Demonstrate one tool turn and one budget rejection end to end. |
