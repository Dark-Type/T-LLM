# Observability and VPS demo

## Local rehearsal

Run the rehearsal from the project root with Docker available.

```sh
python3 deploy/rehearse-demo.py --report /tmp/adlamrub-demo.json
```

It runs the Rust CLI and Telegram fixture through a shared session, verifies a file edit and passing Bash test in Docker, verifies compaction and recall after restarting the backend, and checks a durable reminder while the client is closed. It then starts a separate Compose project with real LiteLLM, PostgreSQL, and Jaeger and a deterministic Ollama endpoint. The report includes the connected run trace timeline, both LiteLLM accounting records, total tokens, and spend. The rehearsal shuts down its temporary Compose project after collecting the evidence.

## Enable observability on the VPS

Add `compose.observability.yaml` to the Compose profile after your gateway override. Jaeger stores traces in a Badger volume with a 48-hour retention period. The OTLP receiver is reachable inside Docker. The Jaeger and LiteLLM Admin UIs bind to VPS loopback on ports 16686 and 4000. Override the host ports with `ADLAMRUB_JAEGER_PORT` and `ADLAMRUB_LITELLM_UI_PORT` if required. [Jaeger storage](https://www.jaegertracing.io/docs/2.23/storage/badger/), [LiteLLM OpenTelemetry](https://docs.litellm.ai/docs/observability/opentelemetry_v2)

After completing [base deployment](README.md#run-the-same-stack-on-a-vps), [Telegram setup](clients.md#enable-telegram), [sandbox setup](README.md#workspace-sandbox), and [reminder setup](integrations.md#telegram-reminders), start the demo services. Set the sandbox workspace to a dedicated fixture directory.

```sh
export COMPOSE_FILE=compose.yaml:compose.sandbox.yaml:compose.integrations.yaml:compose.telegram.yaml:compose.observability.yaml
docker compose up -d --build --wait agent telegram caddy
```

From your workstation, forward the dashboard ports through SSH.

```sh
ssh -N -L 16686:127.0.0.1:16686 -L 4000:127.0.0.1:4000 user@your-vps
```

Open [Jaeger](http://127.0.0.1:16686) for traces and the [LiteLLM Admin UI](http://127.0.0.1:4000/ui) for usage and spend. Sign in to LiteLLM with your existing administrator credentials. Select the agent's inference key or models in its Usage and Logs tabs. Zero USD spend is expected for the local Ollama routes. [LiteLLM Admin UI](https://docs.litellm.ai/docs/proxy/ui), [Spend logs](https://docs.litellm.ai/docs/proxy/cost_tracking#spend-logs-api---individual-transaction-logs)

If the agent runs outside Compose, set `OTEL_EXPORTER_OTLP_ENDPOINT` to an OTLP HTTP base URL or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` to the full traces endpoint. `OTEL_SERVICE_NAME` defaults to `adlamrub-agent`. The spans record run and session identifiers, states, timings, tool names, model aliases, and usage fields. Prompt text, tool arguments, and tool output are excluded. [OpenTelemetry exporter configuration](https://opentelemetry.io/docs/languages/sdk-configuration/otlp-exporter/)

## Live walkthrough

1. **Handoff.** Send `/new VPS rehearsal` in Telegram. Send “Remember that the demo project is named Cedar Observatory.” Copy the returned run ID and session ID. In the CLI, use `adlamrub watch RUN_ID` and `adlamrub history SESSION_ID` to follow and reopen the same conversation.
2. **Sandbox.** In the dedicated workspace, create `value.txt` with `0` and `tests/check.sh` with `test "$(cat value.txt)" = 42 && echo "fixture passed"`. Submit the edit and test request from the CLI or GUI with `workspace-read,workspace-write,workspace-shell`. Review and approve the edit and the test command individually. Keep the run ID for the trace.
3. **Compaction.** Send short unrelated turns until logs show `conversation compacted` in this session. The prompt retains up to eight recent complete turns, so count the other completed turns already in the session. Ask “What is the demo project named?” and verify that it recalls Cedar Observatory.
4. **Reminder.** Use `/task reminder` in Telegram or grant `reminder` for one run in another client. Give a future deadline and an explicit timezone. Review and approve the exact reminder in the CLI or GUI. Wait for the reply confirming the reminder ID, then close the clients and show the notification arriving in Telegram.
5. **Trace.** Remove hyphens from the sandbox run UUID and open `http://127.0.0.1:16686/trace/TRACE_ID`. Expand `adlamrub.run` to show queue wait, model calls with LiteLLM child spans, and the file and shell tool spans. Open the matching LiteLLM log rows by model-response ID to show input tokens, output tokens, and spend.

For a smaller trace check on an already running stack, run the following command on the Docker host.

```sh
python3 deploy/trace-smoke.py --model-timeout 420 --report /tmp/adlamrub-trace.json
```
