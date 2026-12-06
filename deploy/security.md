# Security audit and release checks

Treat the current build as a single-owner local demo. Use disposable files and fixture credentials until the deployment checks pass. The audit covers the v1 API, model and tool permissions, execution isolation, client data handling, and dependency advisories. A local audit cannot certify the eventual VPS or every provider and client combination.

## Findings and fixes

| Priority | Finding | Control in this build |
| --- | --- | --- |
| High | A model response could invoke any configured tool, including tools that modify files, create durable reminders, or contact external services. | Authenticate the scope grant separately from prompt text. Filter discovery and dispatch by grant. Reject requests for unregistered tools. Persist the scope with each run and require the same scope when replaying its idempotency key. |
| High | Shell jobs could make unchecked persistent edits in the workspace. | Give shell jobs a read-only workspace mount. Use `write_text` for changes. It verifies the previously read SHA-256 before replacing an existing file and protects create-only paths from overwrite. Structured reads and edits reject symlinks and multiply linked files. |
| High | SQLite and its sidecars could inherit group or other read permissions on Unix. GUI retries could persist raw message text in WebView storage. | Create SQLite files with private permissions and tighten existing file and sidecar permissions on Unix. Reject linked database files. Keep draft retries in memory and clear legacy stored drafts at app startup. |
| High | A Telegram reply could recall private facts from a different session. | Restrict automatic recall on Telegram to the selected session. Other clients retain their owner-wide recall. The bot's shared bearer token still needs to be replaced with a restricted service credential for a sensitive deployment. |
| High | A granted tool scope could still execute a different action from the one the owner intended. | Require a separate, expiring, single-use decision for each workspace edit, shell command, and reminder. Preview the exact inputs and bind the scheduler's destination across restarts. |
| High | The public reverse proxy used an outdated release and allowed long or unbounded request reads. | Run a static Caddy 2.11.9 build with patched Go modules in a minimal image. Keep a read-only root, cap header size and request time, disable the admin API and early data, and bind published ports to loopback by default. |
| Medium | Retrieved summaries were placed in the system message. Plain CLI output could render terminal control characters from model or user content. | Supply historical reference data in its own assistant message. Replace control characters in human-readable CLI output, preserving line breaks and tabs. |
| Medium | Structured logs accepted model-supplied tool identifiers and unvalidated gateway call IDs. | Log registered tool names and validated gateway identifiers. Keep model tool-call IDs in the conversation transcript for native tool calling. |
| Medium | A private-HTTP opt-in accepted public origins. Telegram could fetch URLs from messages for previews. | Allow cleartext only for loopback, private IP literals, and the configured Docker `agent` hostname. Bypass proxies for cleartext and disable Telegram link previews for bot replies and reminders. |
| Medium | An authenticated client could fill an unbounded pending run queue. | Cap the queue at 64 runs and return HTTP 429 for new submissions when full. Identical retries still resolve to their existing run. |
| Medium | The bundled SQLite version was affected by a local disclosure advisory. The skill YAML parser depended on an unmaintained library. | Upgrade to `rusqlite` 0.41.1 with `libsqlite3-sys` 0.39.1. Use a maintained YAML parser with depth and event limits. Scan both Rust lockfiles and the npm lockfile in CI. |

[RustSec SQLite advisory](https://rustsec.org/advisories/RUSTSEC-2026-0459) · [Caddy 2.11.9 release](https://github.com/caddyserver/caddy/releases/tag/v2.11.9) · [OWASP prompt injection prevention](https://cheatsheetseries.owasp.org/cheatsheets/LLM_Prompt_Injection_Prevention_Cheat_Sheet.html)

## Run permissions

Chat and `clock_utc` are available without a grant. The bearer token authenticates the owner. An optional `X-Adlamrub-Tool-Access` header authorizes the named tools on one run, subject to server configuration. The HTTP body and run states stay compatible with v1. A grant applies to any matching calls within that run. It expires with the run and cannot be inherited by a follow-up.

The agent masks configured secret values and recognizable credentials before sending text to LiteLLM for chat, compaction, vision prompts, and embeddings. Masks have no reverse mapping. This protection covers text and JSON tool results. Screenshot pixels, raw audio, and arbitrary unlabeled secrets are outside the detector's coverage. Chat transcripts and exact approvals remain in the server's private SQLite database. Paste device credentials in the local Devices editor.

| Scope | What the model may do |
| --- | --- |
| `workspace-read` | List paths, read UTF-8 files and instructions, and discover or load skills from the dedicated workspace. |
| `workspace-write` | Create or replace UTF-8 files through the checked editor. Grant `workspace-read` too when editing existing content. |
| `workspace-shell` | Run Bash commands with a read-only workspace and bounded temporary storage. The default job network is `none`. |
| `web-search` | Send model-generated queries to SearXNG. The configured search engines can receive those queries. |
| `calendar-read` | Read events from the configured calendar providers. |
| `github-read` | Look up repositories and issues within the configured credential's access. |
| `reminder` | Schedule Telegram messages to the configured owner. The grant can create multiple reminders. |
| `external-mcp` | Invoke tools on configured third-party MCP allowlists. Their effects and data handling depend on the server and credential. |

Use `adlamrub send --tool-access workspace-read SESSION_ID "List the workspace"` to select an explicit scope. The GUI uses `ask` and prompts for each model-selected tool except the UTC clock. Telegram direct messages can use `/task reminder <message>` and the three read or search integration scopes. Forwarded and inline-bot messages carry no grants. [v1 contract](../contracts/openapi.yaml)

### Exact action reviews

An authenticated owner must approve each file edit, Bash command, reminder, CubeTouch press, and light action individually. The optional local folder reader asks for the exact directory before reading it. Its read-only grant is limited to that run. Reviews include the exact action and target. Terminal and GUI previews display control characters as escapes. A review expires after two minutes. The single worker holds its place in the queue while it waits. Cancelling or restarting voids unused approvals. A consumed record means the worker released an action, so check the run for the outcome.

The sandbox rechecks the file hash on execution and rejects a preview binding from a different runner instance or different arguments. Shell approval covers the command, workspace, working directory, timeout, and network. Files that the command reads or executes can change between review and execution. Reminder delivery uses the confirmed bot ID, chat ID, and provider base. Reminders persisted before destination binding remain in SQLite and fail closed when due. [Approval contract](../contracts/runtime-v1.md#action-approvals)

## Deployment checks

1. **Contain Docker daemon access.** Give the launcher a dedicated, disposable VM or an independently isolated rootless runner. Verify its actual UID mapping, network, and mount behavior on the target host. A read-only bind of `/var/run/docker.sock` still grants the launcher control of that daemon. Keep the socket out of job containers and keep the sandbox endpoint private. Verify time and resource limits with sandbox fixtures. Keep shell networking disabled for untrusted workloads. [Docker daemon security](https://docs.docker.com/engine/security/) · [Docker rootless mode](https://docs.docker.com/engine/security/rootless/)
2. **Separate owner access and external delivery.** The v1 token grants all session history, including conversations started in other clients. A configured Telegram adapter uses that same token and can return history and results over Telegram. Use fiction and fixtures with the adapter until it has a separate credential scoped to explicit shared sessions and the bot's mutation permissions. Keep the hosted owner API on a private network when possible. Verify TLS, HTTP-to-HTTPS redirects, and that only intended ports are reachable from outside the VPS.
3. **Review third-party effects.** The exact approval gate covers the three built-in actions above. Disable unreviewed external MCP servers. Keep sensitive context separate from external tools or review outbound payloads before sending. [OWASP excessive agency](https://genai.owasp.org/llm2026/llm032026-excessive-agency/)
4. **Protect data and credentials.** Store the SQLite and PostgreSQL volumes on encrypted storage and back them up with separate access controls. Test a restore using an isolated copy. Cover the transcript, reminders, embeddings, and backups in a retention and deletion policy. On Windows, verify the database directory ACL and BitLocker settings. Generate separate random credentials for the owner, sandbox, LiteLLM admin, and inference client. Keep credentials and repository metadata out of the mounted workspace. Confirm the telemetry and spend logs contain no prompt, tool payload, or access token. Enabling a hosted model sends prompt context to the selected provider.
5. **Triage actual artifacts.** Scan the exact image digests and architectures deployed. The local Caddy result is below. The PostgreSQL and LiteLLM images also need review. Track the RustSec warnings for `chrono`, `chrono-tz`, and the GUI's transitive Linux GTK and proc-macro stack. Verify the Windows, Linux, and Android release clients with the approval and reconnect tests.
6. **Bound and monitor a hosted instance.** Configure ingress request limits for the actual network and an authentication failure alert without logging bearer tokens. Set gateway budgets and volume quotas. Check rotation and emergency shutdown of integration credentials and pending delivery. Run the local rehearsal and repeat the staging checks with test accounts before connecting real providers or records. [Demo rehearsal](demo.md)

## Caddy image findings

| Earlier finding | Change verified in the local ARM64 image |
| --- | --- |
| `CVE-2026-140044` in BusyBox | BusyBox and its OpenRC service are absent from the runtime image. |
| `CVE-2026-107891` in musl | The static proxy runs in a `scratch` image without musl. |
| `CVE-2026-78661` in `golang.org/x/net` | The Caddy binary reports `v0.62.0`. |
| `CVE-2026-116591` in `github.com/klauspost/compress` | The Caddy binary reports `v1.20.2`. |

Docker Scout no longer reports the four original findings. With findings that lack a fixed release included, the ARM64 scan reports one high finding in transitive `go-jose/v3` and zero critical findings. `CVE-2026-116587` has no patched v3 release. Smallstep has merged a migration to v4, so reassess when a release contains it. The current Caddy configuration exposes an HTTPS proxy for the v1 API and health endpoints. [BusyBox advisory](https://access.redhat.com/security/cve/cve-2026-140044) · [Alpine musl release notes](https://www.alpinelinux.org/posts/alpine-3.21.9-3.22.7-3.23.7-3.24.3-released/) · [Go HTML parser advisory](https://pkg.go.dev/vuln/GO-2026-6860) · [Go zstd advisory](https://github.com/advisories/GHSA-fpmh-frq8-7rj8) · [Go JOSE advisory](https://github.com/advisories/GHSA-mgcc-cww5-fp2q) · [Smallstep migration](https://github.com/smallstep/certificates/pull/2848)

## Repeat the checks

```sh
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo audit --file Cargo.lock
cargo audit --no-fetch --file apps/adlamrub-gui/src-tauri/Cargo.lock
npm --prefix apps/adlamrub-gui audit
python3 deploy/rehearse-demo.py
```

The tests check that unauthorized or ungranted actions cannot reach a tool, persisted permissions and idempotency survive restart, denied actions leave fixtures untouched, the shell cannot write to its workspace, and approved edits and reminders still work. Run the platform client smoke tests separately for each release target. [Client smoke tests](clients.md#verify-the-handoff)
