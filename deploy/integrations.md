# Integration setup

Add `compose.integrations.yaml` to the files for an existing [local deployment](README.md#start-locally). Set `BURMALDA_SEARXNG_SECRET` in `.env` to a random value such as the output of `openssl rand -hex 32`. Keep provider credentials in the private environment files below.

```sh
export COMPOSE_FILE=compose.yaml:compose.integrations.yaml
docker compose up -d --build --wait agent
```

Place the integration override after any model-provider override. The agent continues to use its existing SQLite volume and LiteLLM key. SearXNG runs on a private Docker network and exposes JSON search to the agent. For an agent running directly on the host, set `BURMALDA_SEARXNG_URL` to the base URL of your private instance with JSON enabled. [SearXNG Search API](https://docs.searxng.org/dev/search_api.html)

## Telegram reminders

Set `BURMALDA_REMINDERS_ENABLED=true`, `BURMALDA_TELEGRAM_BOT_TOKEN`, and the numeric `BURMALDA_TELEGRAM_OWNER_ID` in `.env`. Open the bot's private chat and send `/start` before scheduling. If you already run the [Telegram channel](clients.md#enable-telegram), reuse the same bot token and owner ID.

Grant `reminder` for the run, or use `/task reminder <message>` in Telegram. Give a specific time with a timezone, then approve the exact text, time, bot, and chat in the CLI or GUI. The scheduler stores the approved destination and UTC deadline in SQLite and delivers the reminder while clients are offline. It retries temporary failures and Telegram rate limits. It fails delivery if the approved destination changes or the reminder predates destination binding. Delivery is at least once if the service stops after Telegram receives a message and before SQLite records success. [Review an action](clients.md#review-an-action), [Telegram Bot API](https://core.telegram.org/bots/api)

## Personal Google Calendar

Enable Google Calendar API in your Google Cloud project and create a Desktop OAuth client. Download its client JSON. If the consent screen is in testing, add the owner's Google account as a test user. Run the authorization helper on the computer where you will open the consent link.

```sh
python3 deploy/authorize-google-calendar.py /path/to/desktop-oauth-client.json
```

The helper requests read access to Calendar events and saves the refresh token in `.env.calendar`. Transfer that file privately to the deployment directory if the backend is hosted elsewhere. The agent exchanges the refresh token for an access token and uses OAuth client credentials only on the backend. Set `BURMALDA_GOOGLE_CALENDAR_ID` in `.env.integrations` to choose a calendar. The default is `primary`. Restart the agent to load the credential file. [Google desktop OAuth](https://developers.google.com/identity/protocols/oauth2/native-app), [Calendar events](https://developers.google.com/workspace/calendar/api/v3/reference/events/list), [Calendar quotas](https://developers.google.com/workspace/calendar/api/guides/quotas)

## External calendar and GitHub

Set any of these values in the private `.env.integrations` file and restart the agent.

| Variable | Purpose |
| --- | --- |
| `BURMALDA_ICAL_FEED_URL` | HTTPS URL for one read-only iCalendar feed. Use the direct URL if the publisher provides redirects. |
| `BURMALDA_ICAL_TIME_ZONE` | IANA timezone fallback for floating and date-only values. Defaults to UTC. |
| `BURMALDA_GITHUB_ENABLED` | Set to `true` to enable repository and issue lookup. |
| `BURMALDA_GITHUB_TOKEN` | Optional fine-grained token with repository metadata and Issues read access. Without a token lookup uses public GitHub data and its anonymous quotas. |

The feed reader supports all-day events, IANA timezone identifiers, recurrence rules, recurrence dates, exclusions, and individual moved or cancelled occurrences. It reports unsupported events, such as entries with custom timezone definitions it cannot resolve. Search, calendar, and GitHub responses are bounded before reaching the model. [iCalendar format](https://www.rfc-editor.org/rfc/rfc5545), [GitHub repository API](https://docs.github.com/en/rest/repos/repos#get-a-repository), [GitHub issues API](https://docs.github.com/en/rest/issues/issues#get-an-issue), [GitHub REST rate limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api)

## Verify integrations

```sh
cargo build --locked -p burmalda-agent
python3 tests/integrations_smoke.py
```

The smoke test drives the real agent with deterministic provider fixtures. It checks an OAuth refresh and subsequent token reuse, recurring and all-day iCalendar events, GitHub errors and rate limits, and SearXNG results. It stops the agent before a reminder is due, restarts it against the same SQLite file, and verifies Telegram delivery after a retry. The fixture uses no provider credentials.
