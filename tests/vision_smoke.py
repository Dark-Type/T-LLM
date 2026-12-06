"""Verify an image-only practice code becomes an exact, approved tool action."""

import argparse
import base64
from contextlib import ExitStack
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import sqlite3
import struct
import subprocess
import sys
import tempfile
from threading import Event, Thread
import time
from urllib.request import Request, urlopen
from uuid import uuid4
import zlib

from channels_smoke import Handler, kill, wait_for

CODE = "4279"
VISUAL_REQUEST = (
    "Use computer_observe first. Then read the four large digits in the screenshot and call "
    "computer_propose to enter exactly those digits in the Practice note field. Use the exact snapshot_id "
    "and element_id strings returned by computer_observe. After the approved input is applied, end the turn."
)
TEXT_REQUEST = f"Use computer_observe and then computer_propose to enter {CODE} in Practice note."
DIGITS = {
    "4": ("10010", "10010", "10010", "11111", "00010", "00010", "00010"),
    "2": ("01110", "10001", "00001", "00110", "01000", "10000", "11111"),
    "7": ("11111", "00001", "00010", "00100", "01000", "01000", "01000"),
    "9": ("01110", "10001", "10001", "01111", "00001", "00001", "01110"),
}


def screenshot():
    """Render the synthetic practice window directly to an in-memory PNG."""
    width, height = 480, 320
    pixels = bytearray(b"\xf3\xf6\xf9" * width * height)

    def fill(x, y, w, h, color):
        for line in range(y, y + h):
            start = (line * width + x) * 3
            pixels[start:start + w * 3] = color * w

    fill(0, 0, width, 35, b"\x23\x35\x48")
    for i, color in enumerate((b"\xfc\x7c\x73", b"\xf8\xd0\x6c", b"\x8a\xd6\x99")):
        fill(13 + 15 * i, 14, 8, 8, color)
    fill(45, 65, 390, 160, b"\xff\xff\xff")
    fill(45, 250, 390, 44, b"\xc5\xd6\xe7")
    fill(48, 253, 384, 38, b"\xff\xff\xff")
    for index, digit in enumerate(CODE):
        for y, row in enumerate(DIGITS[digit]):
            for x, mark in enumerate(row):
                if mark == "1":
                    fill(100 + 75 * index + 12 * x, 102 + 12 * y, 12, 12, b"\x13\x20\x29")

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    rows = b"".join(b"\0" + pixels[i:i + width * 3] for i in range(0, len(pixels), width * 3))
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def device(mode):
    selection = {"device_id": str(uuid4()), "target_id": str(uuid4())}
    target = {**selection, "device_label": "Vision fixture", "window_label": "Practice form", "simulated": True}
    session = None
    snapshot = None
    element = None
    note = ""
    for line in sys.stdin:
        request = json.loads(line)
        match request:
            case {"op": "targets"}:
                value = [target]
            case {"op": "open", "session": binding}:
                assert binding["target"] == target
                session, snapshot, note = binding["id"], None, ""
                value = None
            case {"op": "observe", "control_id": control}:
                assert control == session
                snapshot, element = str(uuid4()), str(uuid4())
                value = {"snapshot_id": snapshot, "selection": selection, "elements": [
                    {"id": element, "role": "text_field", "label": "Practice note", "value": note,
                     "supported_inputs": ["type_text"]},
                ]}
                assert request.get("include_screenshot", False) == (mode != "text")
                if request.get("include_screenshot") and not note:
                    value["screenshot_png"] = (
                        base64.b64encode(screenshot()).decode() if mode != "invalid" else "not a PNG"
                    )
            case {"op": "execute", "control_id": control, "proposal": proposal, "expires_at_ms": expires}:
                assert control == session and snapshot == proposal["snapshot_id"] and element == proposal["element_id"]
                assert expires > time.time_ns() // 1_000_000
                assert proposal["input"] == {"kind": "type_text", "text": CODE}
                note, snapshot = CODE, None
                value = None
            case {"op": "stop", "control_id": control}:
                assert control == session
                session, snapshot, note = None, None, ""
                value = None
            case _:
                raise AssertionError("Unexpected fixture request")
        print(json.dumps({"value": value}), flush=True)


def tool(id_, name, arguments):
    return {"choices": [{"finish_reason": "tool_calls", "message": {
        "content": None, "tool_calls": [
            {"id": id_, "type": "function", "function": {"name": name, "arguments": json.dumps(arguments)}},
        ],
    }}]}


class TestGateway(Handler):
    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = data["messages"]
        images = [part for item in messages if isinstance(item["content"], list)
                  for part in item["content"] if part["type"] == "image_url"]
        last_tool = next((item for item in reversed(messages) if item["role"] == "tool"), None)
        if last_tool is None:
            assert data["model"] == "burmalda-chat" and not images
            response = tool("inspect", "computer_observe", {})
        elif last_tool["tool_call_id"] == "inspect":
            observed = json.loads(last_tool["content"])["value"]
            vision = self.server.mode == "vision"
            assert data["model"] == ("burmalda-vision" if vision else "burmalda-chat")
            assert bool(images) == vision
            if vision:
                image, = images
                assert image["image_url"]["url"] == "data:image/png;base64," + base64.b64encode(screenshot()).decode()
                assert observed["snapshot_id"] in messages[-1]["content"][0]["text"]
                assert CODE not in messages[1]["content"] and observed["elements"][0]["value"] == ""
                self.server.saw_image = True
            response = tool("write-note", "computer_propose", {
                "snapshot_id": observed["snapshot_id"], "element_id": observed["elements"][0]["id"],
                "input": {"kind": "type_text", "text": CODE},
            })
        else:
            assert data["model"] == "burmalda-chat" and not images
            assert json.loads(last_tool["content"]) == {"ok": True, "value": {"status": "applied"}}
            response = {"choices": [{"finish_reason": "stop", "message": {"content": "Done."}}]}
        return self.reply(response)


def poll_rss(pid, stop, samples):
    while not stop.is_set():
        output = subprocess.check_output(["ps", "-axo", "pid=,ppid=,rss="], text=True, timeout=2)
        processes = [tuple(map(int, line.split())) for line in output.splitlines() if line.strip()]
        family = {pid}
        while True:
            children = {child for child, parent, _ in processes if parent in family} - family
            if not children:
                break
            family.update(children)
        samples.append(sum(rss for child, _, rss in processes if child in family) / 1024)
        stop.wait(0.15)


def verify(args, mode, stack, root, rss):
    if args.gateway is None:
        proxy = ThreadingHTTPServer(("127.0.0.1", 0), TestGateway)
        proxy.mode, proxy.saw_image = mode, False
        stack.callback(proxy.server_close)
        Thread(target=proxy.serve_forever, daemon=True).start()
        stack.callback(proxy.shutdown)
        gateway, key = f"http://127.0.0.1:{proxy.server_port}/v1", "fixture"
    else:
        gateway, key = args.gateway, args.gateway_key_file.read_text().strip()
    token = secrets.token_hex(32)
    database = root / "agent.sqlite3"
    log_path = root / "agent.log"
    env = {k: v for k, v in os.environ.items() if not k.startswith(("BURMALDA_", "OTEL_"))}
    env.update(BURMALDA_API_TOKEN=token, BURMALDA_BIND="127.0.0.1:0", BURMALDA_DB=str(database),
               BURMALDA_GATEWAY_URL=gateway, BURMALDA_GATEWAY_KEY=key, BURMALDA_MODEL="burmalda-chat",
               BURMALDA_MAX_OUTPUT_TOKENS="512",
               BURMALDA_DESKTOP_COMPANION=json.dumps([sys.executable, "-B", str(Path(__file__).resolve()), "--device", mode]))
    if mode != "text":
        env["BURMALDA_VISION_ALIAS"] = "burmalda-vision"
    log = stack.enter_context(log_path.open("wb"))
    process = subprocess.Popen([str(args.agent.resolve(strict=True))], env=env, stdout=log, stderr=log)
    stack.callback(kill, process)

    def records():
        return [json.loads(line)["fields"] for line in log_path.read_text().splitlines() if line.endswith("}")]

    def address():
        if process.poll() is not None:
            raise AssertionError("Vision smoke backend failed to start")
        return next((item["address"] for item in records() if "address" in item), None)

    origin = "http://" + wait_for(address, "loopback backend")

    def api(path, body=None, headers=None):
        headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json", **(headers or {})}
        payload = None if body is None else json.dumps(body).encode()
        with urlopen(Request(origin + "/v1" + path, data=payload, headers=headers), timeout=8) as response:
            return json.load(response)

    target, = api("/control/targets")
    for i in range(args.repetitions):
        session = api("/sessions", {"title": "Vision fixture"}, {"Idempotency-Key": secrets.token_hex(16)})
        proof = {"X-Burmalda-Control-Token": secrets.token_hex(32)}
        if args.ollama_pid:
            rss.clear()
        start = time.perf_counter()
        job = api(f"/sessions/{session['id']}/computer-runs", {
            "input": VISUAL_REQUEST if mode == "vision" else TEXT_REQUEST, "channel": "api",
            "selection": {key: target[key] for key in ("device_id", "target_id")},
        }, {**proof, "Idempotency-Key": secrets.token_hex(16)})
        run_id = job["run"]["id"]
        approvals = f"/runs/{run_id}/approvals"

        def pending():
            for record in api(approvals, headers=proof):
                if record["status"] == "pending":
                    return record
            run = api(f"/runs/{run_id}")
            if run["status"] in {"succeeded", "failed", "cancelled"}:
                calls = [(entry["tool"], entry.get("status")) for entry in records()
                         if entry.get("invocation.run_id", entry.get("run_id")) == run_id and "tool" in entry]
                raise AssertionError(
                    f"No visual tool proposal. Run ended {run['status']} ({run.get('error')}). Tools: {calls}"
                )
            return None

        item = wait_for(pending, "exact practice note proposal", timeout=100)
        proposal_ms = (time.perf_counter() - start) * 1000
        assert item["action"]["target"] == target
        assert item["action"]["element"]["label"] == "Practice note"
        proposed = item["action"]["proposal"]["input"]
        assert proposed == {"kind": "type_text", "text": CODE}, proposed
        api(f"{approvals}/{item['id']}", {"decision": "approve"}, proof)

        def completed():
            run = api(f"/runs/{run_id}")
            return run if run["status"] in {"succeeded", "failed", "cancelled"} else None

        run = wait_for(completed, "approved note applied", timeout=100)
        assert run["output"] == "One computer input was applied.", run
        if mode == "vision":
            if args.gateway is None:
                assert proxy.saw_image
            images = [entry["elapsed_ms"] for entry in records() if entry.get("model") == "burmalda-vision"
                      and entry.get("invocation.run_id", entry.get("run_id")) == run_id and "elapsed_ms" in entry]
            assert len(images) == 1, images
            if args.gateway is not None:
                elapsed = (time.perf_counter() - start) * 1000
                memory = f", peak Ollama process-tree RSS {max(rss):.0f} MiB" if rss else ""
                print(f"Run {i + 1}: vision gateway {images[0]} ms, proposal {proposal_ms:.0f} ms, "
                      f"submit-to-finish round trip {elapsed:.0f} ms{memory}", flush=True)
        with sqlite3.connect(database) as db:
            for table in ("run_tool_rounds", "action_approvals"):
                assert db.execute(f"SELECT count(*) FROM {table}").fetchone() == (0,)
    image = base64.b64encode(screenshot())
    for file in root.glob("agent.sqlite3*"):
        assert image not in file.read_bytes()
    assert image not in log_path.read_bytes()
    print(f"Verified {mode} fixture on the owner API with an approved exact action and no persisted snapshot.", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agent", type=Path, default=Path(
        "target/debug/burmalda-agent.exe" if os.name == "nt" else "target/debug/burmalda-agent"
    ))
    parser.add_argument("--device", choices=["text", "vision", "invalid"])
    parser.add_argument("--gateway", help="Loopback LiteLLM URL ending in /v1.")
    parser.add_argument("--gateway-key-file", type=Path)
    parser.add_argument("--ollama-pid", type=int)
    parser.add_argument("--repetitions", type=int, default=1)
    args = parser.parse_args()
    if args.device:
        device(args.device)
        return
    if (args.gateway is None) != (args.gateway_key_file is None) or args.repetitions < 1:
        parser.error("Supply both the gateway and key file, and use a positive repetition count.")
    if args.ollama_pid is not None and args.ollama_pid <= 0:
        parser.error("Use a positive Ollama server process ID.")
    stop = Event()
    rss = []
    monitor = None
    if args.ollama_pid:
        monitor = Thread(target=poll_rss, args=(args.ollama_pid, stop, rss), daemon=True)
        monitor.start()
    try:
        for mode in (["vision"] if args.gateway else ["text", "invalid", "vision"]):
            with tempfile.TemporaryDirectory(prefix="burmalda-vision-smoke-") as directory, ExitStack() as stack:
                verify(args, mode, stack, Path(directory), rss)
    finally:
        stop.set()
        if monitor:
            monitor.join(timeout=2)


if __name__ == "__main__":
    main()
