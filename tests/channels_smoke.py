"""Exercise the real Telegram adapter, CLI, backend, and optionally the actual Tauri webview."""

import argparse
import json
import os
from pathlib import Path
import plistlib
import re
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import ExitStack
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

TOKEN = "fixture-owner-token-at-least-32-characters"
BOT_TOKEN = "12345:fixture-token"
OWNER = 501
API = "http://127.0.0.1:18765"
FIXTURE = "http://127.0.0.1:18766"
APP_ID = "com.adlamrub.assistant"
ORIGINAL = "Remember Cedar Observatory."
HOLD = "Hold this run for cancellation."
COMPUTER = "Enter the practice note using computer control."
WIFI_PRESS = "Turn the configured light on."
HOME_FILE_PROMPT = "Create an empty file named home-save-fixture.txt in my home folder."
HOME_FILE_NAME = "home-save-fixture.txt"
PRESS_DEVICE = {"id": "b812f714-3cc1-4ada-8b6f-bb60055f9a0e", "name": "ClickerFlicker", "kind": "cubetouch"}
PRESS_KEY = "fixture-key-0001"
LIGHT_TOKEN = "fixture-light-token"
DEVICE_MODEL_KEY = "fixture-device-model-token-at-least-32"
COMPUTER_STOP = "Stop before entering the practice note."
PRACTICE_NOTE = "The fixture note was typed."
LOCAL_FILE_PROMPT = "Create a console program in Rust that asks for my name and then greets me. Save it to your desktop."
LOCAL_FILE_NAME = "greet.rs"
LOCAL_FILE_TEXT = '''use std::io;

fn main() {
    println!("What is your name?");
    let mut name = String::new();
    io::stdin().read_line(&mut name).unwrap();
    println!("Hello, {}!", name.trim());
}
'''


def computer_reply(messages, with_click=False):
    def call(id, name, arguments):
        return {"choices": [{"finish_reason": "tool_calls", "message": {
            "content": None,
            "tool_calls": [{"id": id, "type": "function", "function": {
                "name": name, "arguments": json.dumps(arguments),
            }}],
        }}]}

    message = messages[-1]
    match message.get("tool_call_id"):
        case None:
            assert len(messages) == 2
            return call("inspect-window", "computer_observe", {})
        case "inspect-window":
            observed = json.loads(message["content"])["value"]
            field = next(element for element in observed["elements"] if element["role"] == "text_field")
            assert field["value"] == ""
            return call("type-note", "computer_propose", {
                "snapshot_id": observed["snapshot_id"],
                "element_id": field["id"],
                "input": {"kind": "type_text", "text": PRACTICE_NOTE},
            })
        case "type-note":
            result = json.loads(message["content"])
            if not result["ok"]:
                assert result["error"]["code"] in {"approval_denied", "control_closed"}
            return call("verify-window", "computer_observe", {})
        case "verify-window":
            by_id = {item.get("tool_call_id"): json.loads(item["content"])
                     for item in messages if item["role"] == "tool"}
            if by_id["verify-window"]["ok"]:
                observed = by_id["verify-window"]["value"]
                field = next(element for element in observed["elements"] if element["role"] == "text_field")
                assert field["value"] == (PRACTICE_NOTE if by_id["type-note"]["ok"] else "")
                if with_click and by_id["type-note"]["ok"]:
                    button = next(element for element in observed["elements"] if element["role"] == "button")
                    status, = [element for element in observed["elements"] if element["role"] == "label"]
                    assert status["value"] == "No note saved"
                    return call("click-save", "computer_propose", {
                        "snapshot_id": observed["snapshot_id"],
                        "element_id": button["id"],
                        "input": {"kind": "click"},
                    })
            return {"choices": [{"finish_reason": "stop", "message": {"content": PRACTICE_NOTE}}]}
        case "click-save":
            result = json.loads(message["content"])
            if not result["ok"]:
                assert result["error"]["code"] in {"approval_denied", "control_closed"}
            return call("verify-save", "computer_observe", {})
        case "verify-save":
            result = json.loads(message["content"])
            click, = [json.loads(item["content"]) for item in messages if item.get("tool_call_id") == "click-save"]
            if result["ok"]:
                controls = result["value"]["elements"]
                note, = [element for element in controls if element["role"] == "text_field"]
                status, = [element for element in controls if element["role"] == "label"]
                assert note["value"] == PRACTICE_NOTE
                assert status["value"] == ("Practice note saved" if click["ok"] else "No note saved")
            return {"choices": [{"finish_reason": "stop", "message": {"content": PRACTICE_NOTE}}]}
    raise AssertionError("Unexpected computer-use tool result")


class Fixture:
    def __init__(self):
        self.condition = threading.Condition()
        self.updates = []
        self.replies = []
        self.release = threading.Event()
        self.started = threading.Event()
        self.gui = []
        self.fail_ack = True
        self.original_calls = 0
        self.light_changes = []
        self.device_prompts = []


    def install_ble_fixture(self, root):
        self.verified = root / "device.json"
        self.presses = root / "presses.jsonl"
        driver = root / "ble-fixture"
        driver.write_text(f"""#!{sys.executable}
import json
from pathlib import Path
import sys

verified = Path({str(self.verified)!r})
presses = Path({str(self.presses)!r})
device = {PRESS_DEVICE!r}
operation, *args = sys.argv[1:]
if operation == "--vault-list":
    print(verified.read_text() if verified.exists() else "[]")
elif operation == "--vault-add":
    request = json.load(sys.stdin)
    assert request["name"] == device["name"] and request["replace"] is None
    assert json.loads(request["paste"]) == {{
        "mac": "02:00:00:00:00:01", "uuid": "fixture-uuid0001",
        "localKey": {PRESS_KEY!r}, "deviceId": "fixture-device01",
        "category": "kg", "productId": "fixture1", "deviceName": "Fingerbot",
    }}
    verified.write_text(json.dumps([device]))
    print(json.dumps(device))
else:
    assert operation == "--vault-run" and args == [device["id"], "press"]
    assert verified.exists()
    attempts = len(presses.read_text().splitlines()) if presses.exists() else 0
    with presses.open("a") as log:
        print(json.dumps(args), file=log)
    if attempts == 1:
        import os
        import signal
        os.kill(os.getpid(), signal.SIGTERM)
    print(json.dumps({{"acknowledged": True, "requested_trigger_reported": attempts == 0}}))
""")
        driver.chmod(0o700)
        return str(driver)

    def update(self, text, user=OWNER, kind="private", sender=None, forwarded=False):
        with self.condition:
            self.updates.append({
                "update_id": len(self.updates) + 1,
                "message": {
                    "chat": {"id": user, "type": kind},
                    "from": {"id": user if sender is None else sender},
                    "text": text,
                },
            })
            if forwarded:
                self.updates[-1]["message"]["forward_origin"] = {"type": "hidden_user"}
            self.condition.notify_all()


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        fixture = self.server.fixture
        if self.path == "/gui-result":
            fixture.gui.append(body.decode())
            return self.reply({"status": "ok"})
        data = json.loads(body)
        if self.path == "/api/services/light/turn_on":
            assert self.headers["Authorization"] == "Bearer " + LIGHT_TOKEN
            assert data == {"entity_id": "light.fixture_only"}
            fixture.light_changes.append(data)
            return self.reply([])
        if self.path == "/bot" + BOT_TOKEN + "/getUpdates":
            offset = data["offset"] or 0
            with fixture.condition:
                fixture.condition.wait_for(
                    lambda: any(update["update_id"] >= offset for update in fixture.updates),
                    timeout=min(data["timeout"], 1),
                )
                updates = [update for update in fixture.updates if update["update_id"] >= offset]
            return self.reply({"ok": True, "result": updates})
        if self.path == "/bot" + BOT_TOKEN + "/sendMessage":
            assert data["chat_id"] == OWNER
            assert data["link_preview_options"] == {"is_disabled": True}
            if fixture.fail_ack and "Run " in data["text"]:
                fixture.fail_ack = False
                return self.reply({"ok": False}, 503)
            fixture.replies.append(data["text"])
            return self.reply({"ok": True, "result": {"message_id": len(fixture.replies)}})
        if self.path == "/v1/chat/completions":
            if data["model"] == "adlamrub-device":
                assert self.headers["Authorization"] == "Bearer " + DEVICE_MODEL_KEY
                assert PRESS_KEY.encode() not in body and PRESS_DEVICE["id"].encode() not in body
                content = json.loads(data["messages"][-1]["content"])
                assert content["devices"] == [{"slot": 1, "name": PRESS_DEVICE["name"], "kind": "cubetouch"}]
                prompt = content["request"]
                self.server.fixture.device_prompts.append(prompt)
                tool, = data["tools"]
                assert tool["function"]["name"] == "request_device_action"
                if prompt == "Please do not press it.":
                    return self.reply({"choices": [{"message": {"content": "Okay."}}]})
                if prompt != "Press ClickerFlicker once.":
                    assert content["prior_review"] == {"slot": 1, "action": "press"}
                return self.reply({"choices": [{"message": {
                    "tool_calls": [{"id": "local-model-fixture-tool", "type": "function", "function": {
                        "name": "request_device_action", "arguments": json.dumps({"slot": 1, "action": "press"}),
                    }}],
                }}]})
            assert all(value.encode() not in body for value in (PRESS_KEY, PRESS_DEVICE["id"], PRESS_DEVICE["name"], LIGHT_TOKEN))
            messages = data["messages"]
            prompt = messages[-1]["content"]
            tools = {tool["function"]["name"] for tool in data.get("tools", [])}
            if prompt in {WIFI_PRESS, HOME_FILE_PROMPT}:
                light = prompt == WIFI_PRESS
                tool = "light_set" if light else "request_local_file_save"
                assert tool in tools
                assert not light or all(message.get("content") != ORIGINAL for message in messages)
                arguments = {"state": "on"} if light else {"folder": "~", "name": HOME_FILE_NAME, "text": ""}
                return self.reply({"choices": [{"finish_reason": "tool_calls", "message": {
                    "content": None, "tool_calls": [{"id": "wifi-light" if light else "home-file",
                        "type": "function", "function": {"name": tool, "arguments": json.dumps(arguments)}}],
                }}]})
            if messages[-1].get("tool_call_id") == "wifi-light":
                result = json.loads(prompt)
                if result["ok"]:
                    assert result["value"]["status"] == "bridge_accepted"
                    assert fixture.light_changes == [{"entity_id": "light.fixture_only"}]
                    answer = "Wi-Fi bridge accepted the action."
                else:
                    assert result["error"]["code"] == "approval_denied"
                    assert not fixture.light_changes
                    answer = "Wi-Fi action denied."
                return self.reply({"choices": [{"finish_reason": "stop", "message": {"content": answer}}]})
            if messages[-1].get("tool_call_id") == "home-file":
                assert json.loads(prompt)["value"]["status"] == "saved"
                assert (fixture.file_folder / HOME_FILE_NAME).read_bytes() == b""
                return self.reply({"choices": [{"finish_reason": "stop", "message": {"content": "Home file saved."}}]})
            if prompt == "CubeTouch setup check.":
                assert "cubetouch_press" not in tools and "request_client_cubetouch_press" not in tools
                return self.reply({"choices": [{"finish_reason": "stop", "message": {
                    "content": "No CubeTouch is attached to this chat.",
                }}]})
            if tools == {"computer_observe", "computer_propose", "computer_stop"}:
                assert messages[1]["content"] in {COMPUTER, COMPUTER_STOP}
                return self.reply(computer_reply(messages))
            if prompt == "Search for the course fixture.":
                assert "web_search" in tools
                return self.reply({"choices": [{"finish_reason": "tool_calls", "message": {
                    "content": None, "tool_calls": [{"id": "review-search", "type": "function", "function": {
                        "name": "web_search", "arguments": json.dumps({"query": "course fixture"}),
                    }}],
                }}]})
            if messages[-1].get("tool_call_id") == "review-search":
                assert json.loads(prompt)["error"]["code"] == "approval_denied"
                return self.reply({"choices": [{"finish_reason": "stop", "message": {"content": "Search denied."}}]})
            if prompt == LOCAL_FILE_PROMPT:
                assert "request_local_file_save" in tools
                assert "independently of the server workspace" in messages[0]["content"]
                assert "'your desktop' and 'my desktop' as ~/Desktop" in messages[0]["content"]
                return self.reply({"choices": [{"finish_reason": "tool_calls", "message": {
                    "content": None, "tool_calls": [{"id": "local-save", "type": "function", "function": {
                        "name": "request_local_file_save",
                        "arguments": json.dumps({"folder": str(fixture.file_folder), "name": LOCAL_FILE_NAME, "text": LOCAL_FILE_TEXT}),
                    }}],
                }}]})
            if messages[-1].get("tool_call_id") == "local-save":
                outcome = json.loads(prompt)
                if outcome["ok"]:
                    assert outcome["value"]["status"] == "saved"
                    assert (fixture.file_folder / LOCAL_FILE_NAME).read_text() == LOCAL_FILE_TEXT
                    result = "Local file saved."
                else:
                    assert outcome["error"]["code"] == "approval_denied"
                    result = "Local file save denied."
                return self.reply({"choices": [{"finish_reason": "stop", "message": {"content": result}}]})
            if prompt in {"Review this CLI reminder.", "Remind me to check the course fixture in ten minutes."}:
                assert "reminder_schedule" in tools
                reminder = next(item["function"] for item in data["tools"] if item["function"]["name"] == "reminder_schedule")
                assert "opens any required approval card" in messages[0]["content"]
                assert "show its approval card" in reminder["description"]
                due = datetime.now(timezone.utc) + timedelta(minutes=10)
                return self.reply({"choices": [{"finish_reason": "tool_calls", "message": {
                    "content": None, "tool_calls": [{"id": "review-reminder", "type": "function", "function": {
                        "name": "reminder_schedule", "arguments": json.dumps({"due_at": due.isoformat(), "message": "Review fixture"}),
                    }}],
                }}]})
            if messages[-1].get("tool_call_id") == "review-reminder":
                assert json.loads(prompt)["error"]["code"] == "approval_denied"
                return self.reply({"choices": [{"finish_reason": "stop", "message": {"content": "Reminder denied."}}]})
            if prompt == "Check an authorized Telegram run.":
                assert "reminder_schedule" in tools
            if prompt == "/task reminder Check a forwarded Telegram run.":
                assert tools == {"clock_utc"}
            if prompt == "Recall from the GUI.":
                assert "web_search" in tools
            if prompt == ORIGINAL:
                fixture.original_calls += 1
                fixture.started.set()
                fixture.release.wait(timeout=15)
            if prompt == HOLD:
                fixture.release.clear()
                fixture.release.wait(timeout=30)
            if prompt.startswith("Recall"):
                assert any(message.get("content") == ORIGINAL for message in messages)
            return self.reply({"choices": [{
                "finish_reason": "stop", "message": {"content": "Cedar Observatory."}
            }]})
        return self.reply({"error": "Unexpected fixture endpoint"}, 404)

    def reply(self, value, status=200):
        payload = json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        try:
            self.wfile.write(payload)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def log_message(self, *_):
        pass


def wait_for(predicate, label, timeout=25):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.1)
    raise AssertionError("Timed out: " + label)


def ready():
    try:
        with urlopen(API + "/healthz", timeout=0.5) as result:
            return result.status == 200
    except (URLError, TimeoutError, ConnectionError):
        return False


def resolve_bin(directory, stem):
    return str((directory / (stem + (".exe" if os.name == "nt" else ""))).resolve(strict=True))


def kill(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


def adb(*args):
    subprocess.run(["adb", *args], check=True, timeout=70)


def verify(args, root, fixture, stack):
    fixture.file_folder = root.resolve()
    env = dict(os.environ, ADLAMRUB_API_TOKEN=TOKEN, ADLAMRUB_URL=API,
               ADLAMRUB_BIND="127.0.0.1:18765", ADLAMRUB_DB=str(root / "agent.sqlite3"),
               ADLAMRUB_GATEWAY_URL=FIXTURE + "/v1", ADLAMRUB_MODEL="fixture",
               ADLAMRUB_GATEWAY_KEY="fixture", ADLAMRUB_TELEGRAM_BOT_TOKEN=BOT_TOKEN,
               ADLAMRUB_TELEGRAM_API_ORIGIN=FIXTURE, ADLAMRUB_TELEGRAM_OWNER_ID=str(OWNER),
               ADLAMRUB_TELEGRAM_STATE=str(root / "telegram.json"), ADLAMRUB_SEARXNG_URL=FIXTURE,
               ADLAMRUB_COMPUTER_FIXTURE="true",
               ADLAMRUB_REMINDERS_ENABLED="true", RUST_LOG="info",
               ADLAMRUB_LIGHT_BRIDGE_ORIGIN=FIXTURE, ADLAMRUB_LIGHT_BRIDGE_TOKEN=LIGHT_TOKEN,
               ADLAMRUB_LIGHT_ENTITY="light.fixture_only")
    for key in ("ADLAMRUB_CUBETOUCH_BRIDGE_ORIGIN", "ADLAMRUB_CUBETOUCH_BRIDGE_TOKEN", "ADLAMRUB_CUBETOUCH_ENTITY"):
        env.pop(key, None)
    env.pop("ADLAMRUB_LOCAL_BLE_DRIVER", None)
    ble_fixture = args.gui and sys.platform == "darwin"
    ble_driver = fixture.install_ble_fixture(root) if ble_fixture else None

    def launch(binary, name):
        log = stack.enter_context((root / (name + ".log")).open("wb"))
        process_env = dict(env, HOME=str(fixture.file_folder), ADLAMRUB_LOCAL_BLE_DRIVER=ble_driver) if name == "gui" and ble_fixture else env
        if name == "gui" and ble_fixture:
            if args.real_device_model:
                config = Path.home() / ".config/adlamrub/device-model.env"
                model_key = next(line.partition("=")[2] for line in config.read_text().splitlines()
                                 if line.startswith("ADLAMRUB_DEVICE_GATEWAY_KEY="))
                process_env.update(ADLAMRUB_DEVICE_GATEWAY_KEY=model_key, ADLAMRUB_DEVICE_GATEWAY_PORT="4401")
            else:
                process_env.update(ADLAMRUB_DEVICE_GATEWAY_KEY=DEVICE_MODEL_KEY, ADLAMRUB_DEVICE_GATEWAY_PORT="18766")
        process = subprocess.Popen([binary], env=process_env, stdout=log, stderr=log)
        stack.callback(kill, process)
        return process

    cli_bin = resolve_bin(args.bins, "adlamrub")
    bot_bin = resolve_bin(args.bins, "adlamrub-telegram")
    agent_bin = resolve_bin(args.bins, "adlamrub-agent")
    backend = launch(agent_bin, "agent")
    wait_for(ready, "Rust backend")
    with urlopen(Request(API + "/v1/integrations/cubetouch", headers={"Authorization": "Bearer " + TOKEN}), timeout=5) as response:
        assert json.load(response) is False
    bot = launch(bot_bin, "telegram")

    def cli(*command):
        result = subprocess.run([cli_bin, "--json", *command], env=env, check=True,
                                timeout=25, text=True, encoding="utf-8", capture_output=True)
        return json.loads(result.stdout)

    fixture.update("/new Shared handoff")
    wait_for(lambda: any("Shared handoff" in reply for reply in fixture.replies), "Telegram session creation")
    sessions = cli("sessions")
    assert len(sessions) == 1 and sessions[0]["title"] == "Shared handoff", sessions
    session = sessions[0]["id"]
    fixture.update("Spoofed sender", sender=OWNER + 1)
    fixture.update("Other chat", user=OWNER + 1)
    fixture.update("Group chat", kind="group")
    fixture.update(ORIGINAL)
    assert fixture.started.wait(timeout=20), "Telegram run reached the real agent"
    runs = cli("history", session)
    assert len(runs) == 1 and runs[0]["channel"] == "telegram", runs
    original = runs[0]["id"]
    assert cli("status", original)["status"] == "running"
    fixture.release.set()
    assert cli("watch", original)["output"] == "Cedar Observatory."
    wait_for(lambda: any(original in reply and "succeeded" in reply for reply in fixture.replies),
             "Telegram asynchronous completion")
    assert fixture.original_calls == 1, "A retried Telegram update must not rerun the turn"

    followup = cli("send", session, "Recall from the CLI.", "--key", "cli-followup")
    assert cli("watch", followup["id"])["output"] == "Cedar Observatory."
    assert len(cli("history", session)) == 2
    kill(bot)
    launch(bot_bin, "telegram-reconnect")
    last_reply = len(fixture.replies)
    fixture.update("/session")
    wait_for(lambda: any(session in reply for reply in fixture.replies[last_reply:]), "Telegram reconnect")
    # Exercise CLI cancel without adding noise to the handoff session.
    scratch = cli("new", "CLI cancellation")
    blocked = cli("send", scratch["id"], HOLD)
    wait_for(lambda: cli("status", blocked["id"])["status"] == "running", "CLI pending run")
    assert cli("cancel", blocked["id"])["status"] in {"cancelling", "cancelled"}
    assert cli("watch", blocked["id"])["status"] == "cancelled"
    fixture.release.set()

    review = cli("send", scratch["id"], "Review this CLI reminder.", "--tool-access", "reminder")
    approval = wait_for(lambda: next(iter(cli("approvals", review["id"])), None), "CLI reminder review")
    assert approval["action"]["telegram_chat_id"] == str(OWNER) and "Review fixture" in approval["action"]["message"]
    path = f"{API}/v1/runs/{review['id']}/approvals/{approval['id']}"
    for token, payload, expected in [(None, {"decision": "approve"}, 401),
            (TOKEN, {"decision": "approve", "action": {"message": "Different fixture"}}, 400)]:
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = "Bearer " + token
        try:
            urlopen(Request(path, data=json.dumps(payload).encode(), headers=headers), timeout=2)
        except HTTPError as error:
            assert error.code == expected, error.code
        else:
            raise AssertionError("Invalid decision was accepted")
    assert cli("deny", review["id"], approval["id"])["status"] == "denied"
    assert cli("deny", review["id"], approval["id"])["status"] == "denied"
    assert cli("watch", review["id"])["output"] == "Reminder denied."

    def computer_api(path, data=None, proof=None, key=None, expected=200):
        headers = {"Authorization": "Bearer " + TOKEN}
        if proof:
            headers["X-Adlamrub-Control-Token"] = proof
        if key:
            headers["Idempotency-Key"] = key
        payload = None
        if data is not None:
            headers["Content-Type"] = "application/json"
            payload = json.dumps(data).encode()
        request = Request(API + "/v1" + path, data=payload, headers=headers)
        try:
            with urlopen(request, timeout=3) as response:
                assert response.status == expected
                return json.load(response)
        except HTTPError as error:
            assert error.code == expected, error.code
            return json.load(error)

    target, = computer_api("/control/targets")
    assert target["simulated"] and target["window_label"] == "Practice form"
    selection = {name: target[name] for name in ("device_id", "target_id")}
    proof = "1" * 64
    route = f"/sessions/{scratch['id']}/computer-runs"
    request = {"input": COMPUTER, "channel": "api", "selection": selection}
    computer_api(route, request, key="no-proof", expected=403)
    job = computer_api(route, request, proof, "computer-fixture", 202)
    assert computer_api(route, request, proof, "computer-fixture", 202)["control"]["id"] == job["control"]["id"]
    computer_api(route, request, "2" * 64, "computer-fixture", 403)
    computer_run_id = job["run"]["id"]
    approvals = f"/runs/{computer_run_id}/approvals"
    computer_api(approvals, expected=403)
    item = wait_for(lambda: next(iter(computer_api(approvals, proof=proof)), None), "Computer input review")
    assert item["action"]["proposal"]["input"] == {"kind": "type_text", "text": PRACTICE_NOTE}
    change = approvals + "/" + item["id"]
    computer_api(change, {"decision": "approve"}, "2" * 64, expected=403)
    computer_api(change, {"decision": "approve", "text": "different"}, proof, expected=400)
    computer_api(change, {"decision": "approve"}, proof)
    assert cli("watch", computer_run_id)["output"] == "One computer input was applied."
    assert computer_api(f"/runs/{computer_run_id}/control")["status"] == "stopped"
    computer_api(change, {"decision": "approve"}, proof, expected=409)

    request["input"] = COMPUTER_STOP
    proof = "3" * 64
    job = computer_api(route, request, proof, "stop-computer-fixture", 202)
    run_id = job["run"]["id"]
    approvals = f"/runs/{run_id}/approvals"
    item = wait_for(lambda: next(iter(computer_api(approvals, proof=proof)), None), "Computer input before Stop")
    assert computer_api(f"/runs/{run_id}/control/stop", {})["status"] == "stopped"
    computer_api(approvals + "/" + item["id"], {"decision": "approve"}, proof, expected=409)
    assert cli("watch", run_id)["status"] == "cancelled"
    with sqlite3.connect(root / "agent.sqlite3") as db:
        for run_id in [run_id, computer_run_id]:
            params = (run_id.replace("-", ""),)
            for table in ["run_tool_rounds", "action_approvals"]:
                assert db.execute(f"SELECT count(*) FROM {table} WHERE lower(hex(run_id)) = ?", params).fetchone() == (0,)

    if args.gui or args.apk:
        if args.gui:
            gui = args.gui.resolve(strict=True)
            if sys.platform == "darwin" and gui.suffix == ".app":
                with (gui / "Contents/Info.plist").open("rb") as metadata:
                    info = plistlib.load(metadata)
                assert info["NSBluetoothAlwaysUsageDescription"].strip()
                gui = gui / "Contents/MacOS" / info["CFBundleExecutable"]
            launch(str(gui), "gui")
        else:
            adb("install", "-r", str(args.apk.resolve(strict=True)))
            for port in ("18765", "18766"):
                adb("reverse", "tcp:" + port, "tcp:" + port)
                stack.callback(adb, "reverse", "--remove", "tcp:" + port)
            stack.callback(adb, "shell", "am", "force-stop", APP_ID)
            adb("shell", "monkey", "-p", APP_ID, "-c", "android.intent.category.LAUNCHER", "1")
        wait_for(lambda: fixture.gui, "Tauri GUI round trip", timeout=230 if args.real_device_model else 100)
        assert fixture.gui[-1] == "ok", fixture.gui[-1]
        runs = cli("history", session)
        channel = "android" if args.apk else "desktop"
        assert [(run["channel"], run["status"]) for run in runs] == [
            ("telegram", "succeeded"), ("cli", "succeeded"),
            (channel, "succeeded"), (channel, "cancelled"), (channel, "succeeded"),
        ], runs
        assert runs[-1]["input"] == "Tell me the current time.", runs
        if args.gui:
            assert (fixture.file_folder / LOCAL_FILE_NAME).read_text() == LOCAL_FILE_TEXT
        wifi, = [item for item in cli("sessions") if item["title"] == "IoT · Shared handoff"]
        wifi_runs = cli("history", wifi["id"])
        assert [item["input"] for item in wifi_runs] == [WIFI_PRESS, WIFI_PRESS]
        assert [item["output"] for item in wifi_runs] == ["Wi-Fi action denied.", "Wi-Fi bridge accepted the action."]
        assert fixture.light_changes == [{"entity_id": "light.fixture_only"}]
        print("Passed isolated Wi-Fi chat and one authenticated bridge request after exact approval.")
        if ble_fixture:
            assert (fixture.file_folder / HOME_FILE_NAME).read_bytes() == b""
            assert json.loads(fixture.verified.read_text()) == [PRESS_DEVICE]
            assert [json.loads(line) for line in fixture.presses.read_text().splitlines()] == [
                [PRESS_DEVICE["id"], "press"],
            ] * 3
            if not args.real_device_model:
                assert fixture.device_prompts == [
                    "Press ClickerFlicker once.", "Please do not press it.", "Could you give it one quick tap?",
                    "Do it again.", "Do it again.",
                ]
            benchmark, = [item for item in cli("sessions") if item["title"] == "GUI CubeTouch benchmark"]
            assert not cli("history", benchmark["id"])
            with sqlite3.connect(root / "agent.sqlite3") as database:
                dump = "\n".join(database.iterdump())
                assert all(value not in dump for value in (PRESS_KEY, PRESS_DEVICE["id"], PRESS_DEVICE["name"]))
            print("Passed local model tool calling, one invocation per approved press, and separate crash and confirmation messages.")
    fixture.update("/new Permission fixture")
    wait_for(lambda: any("Permission fixture" in reply for reply in fixture.replies), "Create Telegram permission fixture")
    permission_session = cli("sessions")[-1]["id"]
    direct = "Check an authorized Telegram run."
    forwarded = "/task reminder Check a forwarded Telegram run."
    fixture.update("/task reminder " + direct)
    fixture.update(forwarded, forwarded=True)
    wait_for(lambda: len(cli("history", permission_session)) == 2, "Submit both permission checks")
    runs = cli("history", permission_session)
    assert [run["input"] for run in runs] == [direct, forwarded], runs
    assert all(cli("watch", run["id"])["status"] == "succeeded" for run in runs), runs

    fixture.update(LOCAL_FILE_PROMPT)
    wait_for(lambda: any("requested approval" in reply for reply in fixture.replies),
             "Notify the owner about a local file request from Telegram")
    local_run = cli("history", permission_session)[-1]
    assert local_run["input"] == LOCAL_FILE_PROMPT and local_run["status"] == "running"
    local_reviews = f"/runs/{local_run['id']}/approvals"
    local_review = computer_api(local_reviews)[0]
    assert local_review["action"]["kind"] == "client_file_create"
    review_url = local_reviews + "/" + local_review["id"]
    computer_api(review_url, {"decision": "approve"}, expected=409)
    computer_api(review_url, {"decision": "deny"})
    computer_api(review_url + "/local-file/claim", {}, expected=409)
    assert "Local file save denied." in cli("watch", local_run["id"])["output"]

    cancelled_save = cli("send", permission_session, LOCAL_FILE_PROMPT)
    save_run = cancelled_save["id"]
    save_review = wait_for(lambda: next(iter(cli("approvals", save_run)), None), "Local file request from CLI")
    claim_url = f"/runs/{save_run}/approvals/{save_review['id']}/local-file"
    claim = computer_api(claim_url + "/claim", {})
    assert claim["file"]["name"] == LOCAL_FILE_NAME
    computer_api(claim_url + "/claim", {}, expected=409)
    computer_api(claim_url + "/result", {"lease": "11111111-1111-1111-1111-111111111111", "outcome": "saved"}, expected=409)
    cli("cancel", save_run)
    assert cli("watch", save_run)["status"] == "cancelled"
    computer_api(claim_url + "/result", {"lease": claim["lease"], "outcome": "saved"}, expected=409)

    unavailable = cli("send", permission_session, "CubeTouch setup check.", "--tool-access", "cubetouch")
    result = cli("watch", unavailable["id"])
    assert result["status"] == "failed" and result["error"]["code"] == "cubetouch_unconfigured" or (
        result["status"] == "succeeded" and result["output"] == "No CubeTouch is attached to this chat."
    ), result

    proof = "4" * 64
    job = computer_api(route, request, proof, "restart-computer-fixture", 202)
    run_id = job["run"]["id"]
    approvals = f"/runs/{run_id}/approvals"
    item = wait_for(lambda: next(iter(computer_api(approvals, proof=proof)), None), "Computer input before restart")
    kill(backend)
    env["ADLAMRUB_COMPUTER_FIXTURE"] = "false"
    launch(agent_bin, "agent-restart")
    wait_for(ready, "Rust backend after restart")
    assert computer_api("/control/targets") == []
    replay = computer_api(route, request, proof, "restart-computer-fixture", 202)
    assert replay["run"]["id"] == run_id and replay["run"]["status"] == "failed"
    assert replay["control"]["id"] == job["control"]["id"] and replay["control"]["status"] == "stopped"
    assert computer_api(approvals, proof=proof) == []
    computer_api(approvals + "/" + item["id"], {"decision": "approve"}, proof, expected=409)
    computer_api(route, {**request, "input": "Different request"}, proof, "restart-computer-fixture", 409)
    computer_api(route, request, proof, "fixture-disabled", 503)
    print("Passed local computer-use contract, approval binding, Stop, restart, and ephemeral observations.")
    print("Passed Telegram and CLI handoff, polling, cancellation, and reconnect" +
          (" through the Tauri GUI." if args.gui or args.apk else "."))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bins", type=Path, default=Path("target/debug"))
    gui = parser.add_mutually_exclusive_group()
    gui.add_argument("--gui", type=Path)
    gui.add_argument("--apk", type=Path)
    parser.add_argument("--real-device-model", action="store_true",
                        help="Use Qwen through the local device gateway with the fake Bluetooth companion.")
    args = parser.parse_args()
    fixture = Fixture()
    with tempfile.TemporaryDirectory(prefix="adlamrub-channels-") as directory:
        root = Path(directory)
        with ExitStack() as stack:
            server = ThreadingHTTPServer(("127.0.0.1", 18766), Handler)
            server.fixture = fixture
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            stack.callback(server.server_close)
            stack.callback(server.shutdown)
            try:
                verify(args, root, fixture, stack)
            except BaseException:
                for log in sorted(root.glob("*.log")):
                    print(log.name + "\n" + log.read_text(errors="replace")[-3000:])
                raise


if __name__ == "__main__":
    main()
