# Deploy бурмалда on a VPS

```text
macOS / Linux / Windows / Android / Telegram / CLI
  HTTPS -> Caddy -> Rust agent -> LiteLLM -> OpenAI API
                       |             |
                     SQLite       PostgreSQL
```

This Compose deployment runs one agent worker on a Linux VPS. Caddy publishes HTTPS for the v1 API. The agent and LiteLLM communicate on a private network, and PostgreSQL serves LiteLLM's virtual keys, budgets, and spend records. The Rust service keeps the shared queue and history in its SQLite volume.

## Start the stack

1. Install Docker Engine and Docker Compose v2.24 or later on the VPS. Point a DNS name, such as `assistant.example.com`, at the VPS and allow inbound TCP 80 and 443. Caddy uses the hostname to obtain and renew a public TLS certificate. [Docker Engine installation](https://docs.docker.com/engine/install/), [Caddy automatic HTTPS](https://caddyserver.com/docs/automatic-https)
2. Copy the project to the VPS. From its root, create a private environment file.

   ```sh
   (umask 077 && cp .env.example .env)
   ```

   Set `BURMALDA_DOMAIN` to the public hostname and set `OPENAI_API_KEY` to an OpenAI Platform project key. Generate a separate value with `openssl rand -hex 32` for the owner token, the PostgreSQL password, and each LiteLLM credential. Use these formats.

   | Variable | Format and scope |
   | --- | --- |
   | `BURMALDA_API_TOKEN` | Random hex. Configure it in the owner clients to authorize calls to the Rust API. |
   | `POSTGRES_PASSWORD` | Random hex. Passed to PostgreSQL and LiteLLM. |
   | `LITELLM_MASTER_KEY` and `LITELLM_SALT_KEY` | Each uses its own random hex value prefixed with `sk-`. Used inside LiteLLM. |
   | `OPENAI_API_KEY` | OpenAI Platform project API key. Used inside LiteLLM. |

   The default upstream model is GPT-5.4 mini. It supports Chat Completions and function calling. Set `BURMALDA_OPENAI_MODEL` to switch deployments while retaining the gateway alias `burmalda-chat`. OpenAI Platform usage is billed separately from ChatGPT. [OpenAI API quickstart](https://developers.openai.com/api/docs/quickstart), [GPT-5.4 mini](https://developers.openai.com/api/docs/models/gpt-5.4-mini), [OpenAI billing](https://help.openai.com/en/articles/9039756-managing-billing-for-chatgpt-and-the-api-platform)

3. Start the gateway, provision the agent's inference-only key, and start the whole stack. Replace `10` with the gateway budget you want in USD per 30-day period.

   ```sh
   docker compose up -d --wait litellm
   ./deploy/create-gateway-key.sh 10
   docker compose up -d --build --wait
   ```

   The script writes the budgeted key to `.env.gateway`, which Compose passes to the Rust service. Preserve this file and the PostgreSQL volume together. Running the script again with an existing key file keeps the original key and budget. [LiteLLM virtual keys](https://docs.litellm.ai/docs/proxy/virtual_keys)

## Connect a client

Set the client's base URL to `https://assistant.example.com` with your hostname and send `BURMALDA_API_TOKEN` as the bearer token. Use the same [API v1 contract](../contracts/openapi.yaml) and reuse session IDs across devices. The model and gateway credentials stay on the VPS.

```sh
curl -fsS https://assistant.example.com/healthz
docker compose ps
docker compose logs --tail=100 agent litellm
```

Run the session and tool-call example in the [project README](../README.md) with `api=https://assistant.example.com/v1` and the owner token. The health endpoint checks process reachability. A completed tool turn exercises OpenAI authentication and the model routing.

## Persistent data and integrations

- Back up the agent volume, the gateway's PostgreSQL data, and the private environment files. Take a consistent SQLite backup or stop the agent while taking a filesystem snapshot.
- To enable vector memory, configure an embedding deployment in LiteLLM, authorize its alias on the agent's virtual key, and set `BURMALDA_EMBEDDING_MODEL` to that alias in `.env`. The default key script grants access to the chat alias.
- Caddy keeps TLS certificates and account state in its own volume. Normal Compose restarts keep the named volumes.
- MCP servers deployed in the same stack can join the private `model_api` network. The agent's Docker networks are internal. A remote MCP integration requires a deliberately configured route from the agent to that server.
- The Compose application container hosts the API and agent loop. The Linux shell runner is enabled separately on a host with a trusted Docker engine. The Compose deployment does not expose the Docker socket to the agent container.
