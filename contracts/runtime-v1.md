# adlamrub v1 contracts

The OpenAPI document defines the client wire format. The Rust DTOs mirror it. Keep v1 paths, field meanings, status values, and idempotency behavior stable. Clients should accept extra response fields and handle unfamiliar error codes as generic failures. Use a new major version for incompatible changes.

## Client contract

| Operation | Semantics |
| --- | --- |
| Create a session | `POST /v1/sessions` returns the durable session ID. The idempotency key is scoped to session creation. |
| Discover sessions | `GET /v1/sessions` lists shared sessions in creation order. |
| Submit a turn | `POST /v1/sessions/{session_id}/runs` returns HTTP 202, a run snapshot and a relative `Location`. The idempotency key is scoped to the session. |
| Read or resume | Use `GET /v1/sessions/{session_id}/runs` for history and `GET /v1/runs/{run_id}` for a pending run. Submit the next turn to the same session ID. |
| Cancel | `POST /v1/runs/{run_id}/cancel` cancels queued runs immediately. The worker stops waiting locally during cancellation. In-flight external tool effects may still complete. Terminal runs keep their current state. |

Use a unique key per logical submission, such as a UUID. Keep the key with the request until the client learns its ID. Reusing the same key and payload returns the same ID, including after a server restart. A changed title, input, channel, or tool scope set under the same key returns HTTP 409. Replays of run submissions return the current snapshot, which can already be terminal. New run submissions return HTTP 429 with `queue_full` when 64 runs are queued.

One owner bearer token grants access to the shared session list, history, and queue. Keep it in trusted client storage. The gateway and MCP credentials are server-side configuration. `channel` identifies the source of a turn and gives all clients the same access to that turn. A Telegram adapter should restrict incoming chats to the configured owner and map each user update to a stable idempotency key.

The optional `X-Adlamrub-Tool-Access` header accepts explicit scopes or the single value `ask`. The GUI uses `ask` so the model can propose a configured tool and the owner can review each call except the UTC clock. Without the header, the model has chat and `clock_utc`. The scope set or mode is persisted with the submission and bound to the idempotency key. Scope order is immaterial on retries. [Scope reference and data boundaries](../deploy/security.md)

Display **adlamrub** visibly in the UI. Use `desktop` for macOS, Linux, and Windows, `android` for Android, `telegram` for the bot, and `cli` for the terminal. While a run is pending, poll its resource at roughly one-second intervals in the foreground and slow down on network errors. On foregrounding or reconnect, recover IDs from local state or session history. Render the answer for `succeeded`, the error for `failed`, and a cancelled state for `cancelled`. Session and run lists are in creation order. Follow each collection's `next_cursor` until it is null.

The CLI, Telegram bot, and Tauri GUI share the Rust v1 client and DTOs. Host the agent separately so a submitted run can continue while a client closes. The native smoke tests use the same session handoff on all four GUI targets. [Client setup and verification](../deploy/clients.md), [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/)

For the hosted deployment, each client uses the configured HTTPS origin and appends the versioned route. The Docker Compose stack fronts the Rust service with Caddy and keeps LiteLLM, its database, and the default Ollama model on the server. Model selection happens behind the stable gateway alias `adlamrub-chat`. The OpenAI override keeps its provider key on the server. [VPS deployment](../deploy/README.md)

## Action approvals

A client file save is proposed as `client_file_create`. The desktop app claims the reviewed proposal once through `/v1/runs/{run_id}/approvals/{approval_id}/local-file/claim`. It creates the file locally, then reports the outcome with the returned lease to `/local-file/result`. The tool result confirms a save only after the report. Other clients can deny the request or open the same conversation in the desktop app to perform it. The `client-file` scope lets API clients offer this tool without enabling other scopes.

For a locally enrolled CubeTouch, the desktop app submits the turn to `POST /v1/sessions/{session_id}/client-press-runs` with the input and the device's opaque registration ID, name, and kind. Keep Bluetooth credentials on the client. The idempotency key binds the input to that registration. The approval action is `client_cube_touch_press`. Following review, the desktop app revalidates its registration and posts the exact device to `/v1/runs/{run_id}/approvals/{approval_id}/local-press/claim`. A successful claim issues one lease. A second claim returns HTTP 409. Post the lease and `acknowledged` or `unconfirmed` to `/local-press/result`. The identical report can be retried using the same lease.

Workspace file edits, Bash commands, reminders, CubeTouch, and light control require approval of the exact action in any mode. The local folder reader also requires approval of a `workspace_folder` action with the exact path. Its approval allows listing and reading inside that folder for the current run. In `ask` mode, registered calls outside these grants and the UTC clock use a `tool_use` approval with the tool name and validated arguments. Poll `GET /v1/runs/{run_id}/approvals` to review the action. Send the decision to `POST /v1/runs/{run_id}/approvals/{approval_id}`, for example `{ "decision": "deny" }`. Both routes require owner authentication.

The worker keeps the run `running` while it waits. Each review has a two-minute deadline and also stops with the run. An approval authorizes one attempt using the original call arguments and cannot be transferred to another run or call. Shell approvals marked `destructive` also require `"confirm_destructive": true` in the approval body. An approval missing this acknowledgement returns `409 destructive_confirmation_required` and stays pending. The same decision can be retried safely. A different, expired, or voided decision returns `409 approval_closed`. `consumed` records release to the tool, and the run reports its result. Cancellation or restart voids outstanding approvals. The workspace runner checks the reviewed file hash again when writing. The scheduler checks the approved delivery destination on every attempt.

## Worker contract

The opt-in [computer-use contract](computer-use-v1.md) uses the same queue and run states. Computer-use runs have a fixed device-and-window lease and their own transient tool and approval context.

```text
queued -> running -> succeeded | failed
queued -> cancelled
running -> cancelling -> cancelled
```

One worker claims runs in FIFO order and commits a terminal state before claiming the next run. The run budget starts when the worker claims a run and includes tool discovery, model calls, and tool execution. Its default is 900 seconds. Expiry ends the run with `run_timeout`. Tool cleanup has a separate five-second limit. On restart, queued runs are still eligible. An interrupted `running` or `cancelling` run becomes `failed` with code `interrupted`. An interrupted tool call can have completed externally. The same idempotency key still identifies its original run.

The next run receives recent complete turns from its session and can use the persisted summary and recalled owner messages described below. The entire run list stays accessible through the API. An oversized active turn fails with `context_limit`. The prompt limit is a byte estimate. The deployed model's actual token window and gateway settings control its maximum input.

## Rust adapter contract

The implemented Rust interfaces are defined in [agent.rs](../crates/adlamrub-agent/src/agent.rs). Each adapter receives an `Invocation` with the session and run IDs for scoping and correlation.

| Interface | Input and output |
| --- | --- |
| `ModelGateway::complete` | A role-tagged message history and function declarations in. A completion with text or native function calls out. The LiteLLM implementation posts to `{base}/chat/completions`, using the configured alias and key. |
| `ModelGateway::embed` | A batch of input strings in and one vector per input out, in input order. An adapter exposes its optional embedding model ID through `embedding_model`. LiteLLM posts to `{base}/embeddings` using the configured embedding alias and the same inference key. |
| `ToolProvider::open` | Opens a run-scoped tool catalog and returns a `ToolSet`. Plug a workspace or integration catalog in here. |
| `ToolSet::specs` | Names, descriptions and JSON Schema object parameters. The run catalog combines built-ins and allowlisted MCP tools. It supports up to 64 unique names, each with 1–64 ASCII letters, digits, underscores, or hyphens. Schemas are compiled offline before the first model call. An invalid catalog fails the run with `invalid_tool_catalog`. |
| `ToolSet::call` | Receives the invocation, model call ID, registered tool name and parsed JSON argument object. The registry validates the JSON arguments against the declared schema before dispatch. Adapters enforce any domain-specific rules and return a JSON value or a stable `Problem`. |
| `ToolSet::close` | Releases run-scoped resources after a successful open, including after cancellation or timeout. Drop-safe adapters can release resources acquired during an interrupted open. |

The loop replays the model's assistant tool-call message, then one tool message per call with the original `tool_call_id`. The tool message contains a JSON string with either `{"ok":true,"value":...}` or `{"ok":false,"error":{"code":"...","message":"..."}}`. Calls execute in model order, with a default of eight model rounds and a limit of eight calls per round. The registry accepts up to 16 KiB of arguments per call, and the loop returns up to 16 KiB of serialized result data per call. Each tool call has a 30-second default deadline. Invalid arguments, unavailable tools, timeouts and oversized results are returned with the corresponding call ID using `invalid_tool_arguments`, `unknown_tool`, `tool_timeout` and `tool_output_limit`. Empty or reused call IDs fail the batch before dispatch. Use the run and call IDs as deduplication keys when an integration supports them. A tool call is attempted once. The gateway may apply its own model routing and retry policy.

MCP uses JSON-RPC 2.0 over Streamable HTTP at revision `2025-11-25`, including initialization, paginated `tools/list`, and `tools/call`. The adapter accepts JSON and POST SSE responses and forwards the negotiated session ID when one is issued. Session cleanup attempts HTTP DELETE, including when discovery is interrupted after negotiation. Configured server IDs and allowlisted tool names map to `mcp__<server>__<tool>`. Text and structured results are available to the model. MCP server setup and credentials are owned by the backend operator. [MCP lifecycle](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle), [MCP transports](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports), [MCP tools](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)

The service logs structured run and tool events. When an OTLP endpoint is configured, it exports `adlamrub.run`, `adlamrub.run.queue`, `adlamrub.model.call`, and `adlamrub.tool.execute` spans. Jaeger's trace ID is the run UUID without hyphens. Queue spans use the timestamps persisted in SQLite, and gateway requests propagate the model span through W3C `traceparent`. Model spans include the LiteLLM response ID and token counts when available. The LiteLLM Admin UI and spend logs are authoritative for spend. A gateway budget refusal appears as `gateway_budget_exceeded`. [Observability setup](../deploy/demo.md), [LiteLLM OpenTelemetry](https://docs.litellm.ai/docs/observability/opentelemetry_v2)

## Workspace tool contract

The optional sandbox provider registers its tools under `mcp__workspace__`. Paths use forward slashes and are relative to the configured workspace. Use `.` to address the root directory. File operations accept regular UTF-8 files and return at most 8 KiB of text. Structured reads and edits reject parent traversal, symlinks, and multiply linked files.

| Tool suffix | Contract |
| --- | --- |
| `tree` | Returns hierarchical entries for `path` with a default depth of two and a limit of five levels and 64 entries. |
| `read_text` | Returns file text and its SHA-256. |
| `write_text` | Replaces a file atomically when `expected_sha256` matches its current content. Pass explicit `null` to create a new file. A new tree read or text read can refresh stale workspace state. |
| `instructions` | Reads `AGENTS.md` for the target directory or file in root-to-target order. The closest file takes precedence for conflicts. |
| `skills_list` | Discovers skill names and descriptions from YAML frontmatter in `.agents/skills/<name>/SKILL.md` and `skills/<name>/SKILL.md`. The first location takes precedence for duplicate names. |
| `skill_activate` | Loads a discovered skill's Markdown body on demand. |
| `run_shell` | Runs Bash in a fresh Linux container with a read-only workspace mount. Returns exit code, stdout, and stderr. The per-job execution deadline is 10 seconds by default and supports 1–20 seconds. A sandbox deadline or output overflow ends that job and is returned as a tool error. |

The runner's structured result carries its domain error details. The agent returns these through the existing MCP tool-error envelope. [AGENTS.md](https://agents.md/), [Agent Skills specification](https://agentskills.io/specification), [Sandbox setup](../deploy/README.md#workspace-sandbox)

## Context and memory

SQLite retains the original user messages, final answers, and native tool-call rounds. A prompt includes the active turn, up to eight recent complete turns within the byte budget, and a persisted session summary of the older turns. Compaction uses the chat alias with tool declarations omitted. The summary input groups each historical tool call with its result, and the live turn preserves the original tool-call IDs and result messages.

Memory indexes earlier successful user messages. Telegram runs retrieve compacted messages from the selected session. Other clients can also retrieve earlier messages across sessions. The agent batches pending inputs with the current query through LiteLLM's `/v1/embeddings`. SQLite stores each vector with its embedding model ID. The agent ranks matching-model vectors by cosine similarity in Rust and can add up to three relevant excerpts to the prompt. A chat-model switch reuses the same index when the embedding model ID remains the same. A failed embedding lookup leaves the current summary and recent turns available. [LiteLLM embeddings](https://docs.litellm.ai/docs/embedding/supported_embedding), [Qwen3 Embedding](https://ollama.com/library/qwen3-embedding:0.6b)

## Integration tools

The provider environment and authenticated run grant determine which tools appear in the registry. Credentials and provider base URLs are server configuration. Tool arguments never select a provider URL.

| Tool | Arguments and result |
| --- | --- |
| `web_search` | `query` and optional `limit`. Returns SearXNG result links, snippets, and an upstream partial-results flag. |
| `reminder_schedule` | Future RFC 3339 `due_at` and `message`. Returns a durable reminder ID, UTC deadline, and state. Identical submissions within a run return the same reminder. |
| `personal_calendar_events` | RFC 3339 `start` and `end`, and optional `limit`. Lists events in the configured Google Calendar using an OAuth access token cached until near expiry. |
| `external_calendar_events` | Same time-window arguments. Returns read-only iCalendar occurrences, a truncation flag, and the number of malformed or unsupported events skipped. |
| `github_repository` | `owner` and `repo`. Looks up repository metadata. |
| `github_issue` | `owner`, `repo`, and `number`. Looks up one issue, including its state and a bounded body excerpt. |

Calendar queries cover up to 90 days. Lookup limits default to five and accept one through ten results. The reminder scheduler runs independently of the model worker and claims due reminders from SQLite. A restart resumes pending records and retries expired delivery leases. Telegram throttling delays retries, and successful delivery records its Telegram message ID. [Integration setup and smoke test](../deploy/integrations.md)

## Parallel team work

| Workstream | Boundary and acceptance check |
| --- | --- |
| Tauri UI and Telegram or CLI | Use the OpenAPI contract for mocked development. Submit a run in one channel and reopen the session from another. For the assignment, demonstrate at least two channels including Telegram as the asynchronous messenger. |
| Workspace, skills and sandbox | Register through `ToolProvider`. Bind the workspace on the service side. Read a hierarchical tree, read and edit scoped files, resolve `AGENTS.md` from the project root to the target directory with the closest instructions taking precedence, and discover `SKILL.md` by its YAML metadata before loading its body on activation. Use a Linux sandbox for supported Linux commands and an isolated Windows runner for native PowerShell 7+. Native macOS command execution needs an isolated macOS runner if added. Runner OS and client OS are independent. [AGENTS.md](https://agents.md/), [Agent Skills specification](https://agentskills.io/specification) |
| Memory and context | Run the restart integration test to verify the stored summary, historical tool pairs, and owner-wide recall across chat-model changes. |
| Integrations | Run the integration smoke test to check provider calls and a Telegram reminder delivered after a backend restart. |
| Observability | Use the rehearsal to verify a complete agent and LiteLLM trace in Jaeger and reconcile its model calls with LiteLLM's token and spend rows. |
