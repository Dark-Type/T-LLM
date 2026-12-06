"""Exercise the five integration tools through the v1 API using provider fixtures."""

import argparse
import json
import os
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
from urllib.error import URLError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request, urlopen
from uuid import uuid4

TOKEN = "fixture-owner-token-at-least-32-characters"
MESSAGE = "Water the classroom fern."
WINDOW = {"start": "2026-03-20T00:00:00Z", "end": "2026-04-10T00:00:00Z"}
FEED = """BEGIN:VCALENDAR
VERSION:2.0
PRODID:-//Example//Schedule//EN
X-WR-TIMEZONE:Europe/Berlin
BEGIN:VEVENT
UID:club
DTSTART;TZID=Europe/Berlin:20260322T100000
DTEND;TZID=Europe/Berlin:20260322T113000
RRULE:FREQ=WEEKLY;COUNT=3
EXDATE;TZID=Europe/Berlin:20260329T100000
SUMMARY:Club meeting
END:VEVENT
BEGIN:VEVENT
UID:club
RECURRENCE-ID;TZID=Europe/Berlin:20260405T100000
DTSTART;TZID=Europe/Berlin:20260406T120000
DTEND;TZID=Europe/Berlin:20260406T133000
SUMMARY:Rescheduled club meeting
END:VEVENT
BEGIN:VEVENT
UID:exam
DTSTART;VALUE=DATE:20260328
SUMMARY:External exam \\, room 2
END:VEVENT
END:VCALENDAR
""".replace("\n", "\r\n")


def call(id, name, **args):
    return {"id": id, "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}


class Fixture:
    def __init__(self):
        self.token_calls = 0
        self.google_tokens = []
        self.github_requests = []
        self.due = None
        self.attempts = []
        self.deliveries = []
        self.gateway_errors = []

    def completion(self, request):
        messages = request["messages"]
        if messages[0]["content"].startswith("Update the persisted conversation summary"):
            assert "tools" not in request
            return [], "The lookup integrations were exercised successfully."
        user = next(message["content"] for message in reversed(messages) if message["role"] == "user")
        results = {message["tool_call_id"]: json.loads(message["content"])
                   for message in messages if message["role"] == "tool"}
        tools = {tool["function"]["name"] for tool in request["tools"]}
        if user == "Check the default tool policy.":
            assert tools == {"clock_utc"}, tools
            if "ungranted" not in results:
                return [call("ungranted", "reminder_schedule", due_at="2099-01-01T00:00:00Z", message=MESSAGE)], None
            assert results["ungranted"]["error"]["code"] == "unknown_tool"
            return [], "Access denied."
        if user == "Exercise the integrations.":
            assert tools == {"clock_utc", "web_search", "personal_calendar_events", "external_calendar_events",
                             "github_repository", "github_issue"}, tools
            if "repo" not in results:
                return (
                    [
                        call("web", "web_search", query="UTC test", limit=2),
                        call("personal", "personal_calendar_events", **WINDOW),
                        call("personal-cached", "personal_calendar_events", **WINDOW, limit=1),
                        call("feed", "external_calendar_events", **WINDOW),
                        call("repo", "github_repository", owner="octocat", repo="Hello-World"),
                        call("issue", "github_issue", owner="octocat", repo="Hello-World", number=42),
                        call("invalid", "github_repository", owner="octocat", repo=".."),
                        call("limited", "github_issue", owner="octocat", repo="Hello-World", number=43),
                    ], None
                )

            def value(id):
                assert results[id]["ok"], results[id]
                return results[id]["value"]

            assert value("web")["results"][0]["url"] == "https://example.org/utc"
            assert value("personal")["events"][0]["summary"] == "Private appointment"
            assert value("personal-cached")["events"][0]["summary"] == "Private appointment"
            events = value("feed")["events"]
            assert [(event["summary"], event["start"], event["end"]) for event in events] == [
                ("Club meeting", "2026-03-22T10:00:00+01:00", "2026-03-22T11:30:00+01:00"),
                ("External exam , room 2", "2026-03-28", "2026-03-29"),
                ("Rescheduled club meeting", "2026-04-06T12:00:00+02:00", "2026-04-06T13:30:00+02:00"),
            ], events
            assert value("feed")["skipped_events"] == 0, events
            assert value("repo")["name"] == "octocat/Hello-World"
            assert value("issue")["number"] == 42
            assert results["invalid"]["error"]["code"] == "invalid_tool_arguments"
            assert results["limited"]["error"]["code"] == "integration_rate_limited"
            return [], "Lookup tools passed."
        if user == "Deny this reminder.":
            if "deny" not in results:
                due = datetime.now(timezone.utc) + timedelta(minutes=5)
                return [call("deny", "reminder_schedule", due_at=due.isoformat(), message=MESSAGE)], None
            assert results["deny"]["error"]["code"] == "approval_denied", results
            return [], "Reminder not created."
        assert user == "Set a persistent reminder.", user
        assert tools == {"clock_utc", "reminder_schedule"}, tools
        if "schedule" not in results:
            self.due = datetime.now(timezone.utc) + timedelta(seconds=7)
            due_at = self.due.isoformat(timespec="milliseconds")
            return [
                call("schedule", "reminder_schedule", due_at=due_at, message=MESSAGE),
                call("repeat", "reminder_schedule", due_at=due_at, message=MESSAGE),
            ], None
        assert results["schedule"]["ok"] and results["repeat"]["ok"], results
        reminder = results["schedule"]["value"]
        assert reminder == results["repeat"]["value"] and reminder["status"] == "pending"
        return [], f"Scheduled {reminder['id']}."


class ProviderHandler(BaseHTTPRequestHandler):
    def do_POST(self):
        fixture = self.server.fixture
        body = self.rfile.read(int(self.headers["Content-Length"]))
        try:
            if self.path == "/v1/chat/completions":
                calls, text = fixture.completion(json.loads(body))
                response = {"content": text, "tool_calls": calls}
                return self.reply({"choices": [{"message": response, "finish_reason": "tool_calls" if calls else "stop"}]})
            if self.path == "/oauth/token":
                assert parse_qs(body.decode()) == {
                    "client_id": ["fixture-client"], "client_secret": ["fixture-secret"],
                    "refresh_token": ["fixture-refresh"], "grant_type": ["refresh_token"],
                }
                fixture.token_calls += 1
                return self.reply({
                    "access_token": f"fixture-access-{fixture.token_calls}", "expires_in": 3600, "token_type": "Bearer",
                })
            if self.path == "/bot1234:fixture-token/sendMessage":
                message = json.loads(body)
                assert message == {"chat_id": 501, "text": "adlamrub · Reminder\n" + MESSAGE,
                                   "link_preview_options": {"is_disabled": True}}, message
                fixture.attempts.append(datetime.now(timezone.utc))
                if len(fixture.attempts) == 1:
                    return self.reply({"ok": False, "error_code": 429, "parameters": {"retry_after": 1}}, 429)
                fixture.deliveries.append(message)
                return self.reply({"ok": True, "result": {"message_id": 57}})
        except (AssertionError, KeyError, ValueError, StopIteration) as error:
            fixture.gateway_errors.append(str(error))
            return self.reply({"error": "Provider fixture assertion failed."}, 400)
        return self.reply({"error": "Unknown fixture route."}, 404)

    def do_GET(self):
        fixture = self.server.fixture
        parts = urlsplit(self.path)
        query = parse_qs(parts.query)
        if parts.path == "/search":
            assert query == {"q": ["UTC test"], "format": ["json"]}
            return self.reply({"results": [
                {"title": "UTC", "url": "https://example.org/utc", "content": "Reference result."},
                {"title": "Not a link", "url": "javascript:alert(1)", "content": "Ignored."},
            ]})
        if parts.path == "/google/calendars/primary/events":
            auth = self.headers.get("Authorization")
            fixture.google_tokens.append(auth)
            if auth == "Bearer fixture-access-1":
                return self.reply({"error": "Expired access token."}, 401)
            assert auth == "Bearer fixture-access-2", auth
            assert query["singleEvents"] == ["true"] and query["orderBy"] == ["startTime"]
            assert query["maxResults"] in (["1"], ["5"])
            return self.reply({"items": [{
                "id": "appointment", "summary": "Private appointment",
                "start": {"dateTime": "2026-03-24T15:00:00Z"}, "end": {"dateTime": "2026-03-24T16:00:00Z"},
            }]})
        if parts.path == "/schedule.ics":
            assert self.headers.get("Authorization") is None
            return self.write(200, "text/calendar", FEED.encode())
        if parts.path.startswith("/repos/"):
            assert self.headers.get("Authorization") == "Bearer fixture-github"
            assert self.headers.get("Accept") == "application/vnd.github+json"
            assert self.headers.get("X-GitHub-Api-Version") == "2022-11-28"
            fixture.github_requests.append(parts.path)
            if parts.path == "/repos/octocat/Hello-World":
                return self.reply({"full_name": "octocat/Hello-World", "html_url": "https://github.com/octocat/Hello-World"})
            if parts.path == "/repos/octocat/Hello-World/issues/42":
                return self.reply({"number": 42, "title": "Fixture issue", "state": "open"})
            if parts.path == "/repos/octocat/Hello-World/issues/43":
                return self.reply({"message": "Limited."}, 403, {"X-RateLimit-Remaining": "0"})
        return self.reply({"error": "Unknown fixture route."}, 404)

    def reply(self, payload, status=200, headers=None):
        self.write(status, "application/json", json.dumps(payload).encode(), headers)

    def write(self, status, content_type, body, headers=None):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def api(url, path, data=None, access=None):
    headers = {"Authorization": "Bearer " + TOKEN}
    if data is not None:
        headers.update({"Content-Type": "application/json", "Idempotency-Key": str(uuid4())})
    if access:
        headers["X-Adlamrub-Tool-Access"] = access
    payload = json.dumps(data).encode() if data is not None else None
    with urlopen(Request(url + path, data=payload, headers=headers), timeout=3) as reply:
        return json.load(reply)


def wait_for(predicate, label, timeout=15):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        value = predicate()
        if value:
            return value
        time.sleep(0.05)
    raise AssertionError("Timed out: " + label)


def one_run(url, session, text, access=None, review=None):
    run = api(url, f"/v1/sessions/{session}/runs", {"input": text, "channel": "cli"}, access=access)

    def terminal():
        state = api(url, f"/v1/runs/{run['id']}")
        if state["status"] == "running":
            for approval in api(url, f"/v1/runs/{run['id']}/approvals"):
                if approval["status"] != "pending":
                    continue
                assert review is not None, approval
                path = f"/v1/runs/{run['id']}/approvals/{approval['id']}"
                api(url, path, {"decision": review(approval["action"])})
        return state if state["status"] in {"succeeded", "failed", "cancelled"} else None

    result = wait_for(terminal, text)
    assert result["status"] == "succeeded", result
    return result["output"]


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


def smoke(binary, directory, server, fixture):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        _, port = listener.getsockname()
    api_url = f"http://127.0.0.1:{port}"
    provider_url = f"http://127.0.0.1:{server.server_port}"
    database = directory / "agent.sqlite3"
    env = {
        **os.environ,
        "ADLAMRUB_API_TOKEN": TOKEN,
        "ADLAMRUB_BIND": f"127.0.0.1:{port}",
        "ADLAMRUB_DB": str(database),
        "ADLAMRUB_GATEWAY_URL": provider_url + "/v1",
        "ADLAMRUB_MODEL": "integration-fixture",
        "ADLAMRUB_GATEWAY_KEY": "fixture",
        "ADLAMRUB_PROMPT_BYTES": os.environ.get("ADLAMRUB_PROMPT_BYTES", "8192"),
        "ADLAMRUB_EMBEDDING_ALIAS": "",
        "ADLAMRUB_MCP_SERVERS": "[]",
        "ADLAMRUB_SANDBOX_MCP_URL": "",
        "ADLAMRUB_SEARXNG_URL": provider_url,
        "ADLAMRUB_GITHUB_ENABLED": "true",
        "ADLAMRUB_GITHUB_API_URL": provider_url,
        "ADLAMRUB_GITHUB_TOKEN": "fixture-github",
        "ADLAMRUB_GOOGLE_CLIENT_ID": "fixture-client",
        "ADLAMRUB_GOOGLE_CLIENT_SECRET": "fixture-secret",
        "ADLAMRUB_GOOGLE_REFRESH_TOKEN": "fixture-refresh",
        "ADLAMRUB_GOOGLE_CALENDAR_ID": "primary",
        "ADLAMRUB_GOOGLE_TOKEN_URL": provider_url + "/oauth/token",
        "ADLAMRUB_GOOGLE_CALENDAR_API_URL": provider_url + "/google",
        "ADLAMRUB_ICAL_FEED_URL": provider_url + "/schedule.ics",
        "ADLAMRUB_ICAL_TIME_ZONE": "UTC",
        "ADLAMRUB_REMINDERS_ENABLED": "true",
        "ADLAMRUB_TELEGRAM_API_ORIGIN": provider_url,
        "ADLAMRUB_TELEGRAM_BOT_TOKEN": "1234:fixture-token",
        "ADLAMRUB_TELEGRAM_OWNER_ID": "501",
    }

    def launch(log):
        return subprocess.Popen([str(binary)], env=env, stdout=log, stderr=log)

    def ready():
        try:
            return api(api_url, "/healthz")["status"] == "ok"
        except (URLError, TimeoutError, ConnectionError):
            return False

    with (directory / "backend.log").open("wb") as log:
        process = launch(log)
        try:
            wait_for(ready, "backend startup")
            session = api(api_url, "/v1/sessions", {"title": "Integration fixture"})["id"]
            assert one_run(api_url, session, "Check the default tool policy.") == "Access denied."
            assert fixture.token_calls == 0 and not fixture.github_requests and not fixture.attempts
            with sqlite3.connect(database) as connection:
                assert connection.execute("SELECT count(*) FROM reminders").fetchone() == (0,)
            answer = one_run(api_url, session, "Exercise the integrations.", "web-search,calendar-read,github-read")
            assert answer == "Lookup tools passed.", answer
            assert fixture.token_calls == 2, fixture.token_calls
            assert fixture.google_tokens == ["Bearer fixture-access-1", "Bearer fixture-access-2", "Bearer fixture-access-2"]
            assert len(fixture.github_requests) == 3

            def review_reminder(action, decision, previous_attempts=0):
                assert action["kind"] == "reminder" and action["telegram_chat_id"] == "501", action
                assert action["telegram_bot_id"] == "1234" and action["provider_base"] == provider_url + "/", action
                assert action["message"] == "adlamrub · Reminder\n" + MESSAGE, action
                assert datetime.fromisoformat(action["due_at"]) > datetime.now(timezone.utc), action
                assert len(fixture.attempts) == previous_attempts
                return decision

            assert one_run(api_url, session, "Deny this reminder.", "reminder",
                           lambda action: review_reminder(action, "deny")) == "Reminder not created."
            with sqlite3.connect(database) as connection:
                assert connection.execute("SELECT count(*) FROM reminders").fetchone() == (0,)
            answer = one_run(api_url, session, "Set a persistent reminder.", "reminder",
                             lambda action: review_reminder(action, "approve"))
            assert answer.startswith("Scheduled "), answer
            stop(process)
            assert datetime.now(timezone.utc) < fixture.due and not fixture.attempts
            process = launch(log)
            wait_for(ready, "backend restart")
            assert datetime.now(timezone.utc) < fixture.due and not fixture.attempts

            def sent():
                with sqlite3.connect(database) as connection:
                    return connection.execute(
                        "SELECT status, attempts, telegram_message_id FROM reminders"
                    ).fetchall() == [("sent", 2, 57)]

            wait_for(sent, "durable delivery and Telegram Retry-After")
            assert len(fixture.attempts) == 2 and len(fixture.deliveries) == 1
            assert fixture.attempts[0] >= fixture.due - timedelta(milliseconds=1)
            assert (fixture.attempts[1] - fixture.attempts[0]).total_seconds() >= 0.95

            session = api(api_url, "/v1/sessions", {"title": "Destination binding fixture"})["id"]
            answer = one_run(api_url, session, "Set a persistent reminder.", "reminder",
                             lambda action: review_reminder(action, "approve", previous_attempts=2))
            reminder = answer.removeprefix("Scheduled ").removesuffix(".")
            stop(process)
            assert datetime.now(timezone.utc) < fixture.due
            env["ADLAMRUB_TELEGRAM_OWNER_ID"] = "502"
            process = launch(log)
            wait_for(ready, "backend restart with a different recipient")

            def blocked():
                with sqlite3.connect(database) as connection:
                    return connection.execute(
                        "SELECT 1 FROM reminders WHERE lower(hex(id)) = ? AND status = 'failed' AND last_error = 'reminder_destination_changed'",
                        (reminder.replace("-", ""),),
                    ).fetchone()

            wait_for(blocked, "refuse delivery to a changed recipient")
            assert len(fixture.attempts) == 2 and len(fixture.deliveries) == 1
            assert not fixture.gateway_errors, fixture.gateway_errors
        finally:
            stop(process)
    print("Passed SearXNG, OAuth refresh and token reuse, iCalendar recurrence, GitHub lookup and rate limits.")
    print("Passed exact reminder approval, denial, deduplication, retry, restart, and rejection of a changed recipient.")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--agent", type=Path, default=Path("target/debug/adlamrub-agent"))
    args = parser.parse_args()
    fixture = Fixture()
    with tempfile.TemporaryDirectory(prefix="adlamrub-integrations-") as temp:
        root = Path(temp)
        server = ThreadingHTTPServer(("127.0.0.1", 0), ProviderHandler)
        server.fixture = fixture
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            smoke(args.agent.resolve(strict=True), root, server, fixture)
        except BaseException:
            if (log := root / "backend.log").exists():
                print(log.read_text(errors="replace")[-6500:])
            print(fixture.gateway_errors)
            raise
        finally:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    main()
