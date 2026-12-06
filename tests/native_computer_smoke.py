"""Run a local native fixture demo with a human picker selection and approval."""

import argparse
from contextlib import ExitStack
import json
from http.server import ThreadingHTTPServer
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
from threading import Event, Thread
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from channels_smoke import COMPUTER, PRACTICE_NOTE, Handler, computer_reply, kill, wait_for
from native_safety import AndroidWitness, PREFIX, reply as safety_reply, run_safety_checks


def check_startup(args, root, stack):
    path = root / "control.sock"
    name = "Adlamrub Computer Control"
    executable = args.apps / f"{name}.app" / "Contents" / "MacOS" / name
    companion = subprocess.Popen([
        str(executable.resolve(strict=True)), "--socket", str(path), "--agent-pid", str(os.getpid()),
    ])
    stack.callback(kill, companion)
    wait_for(path.exists, "native companion socket")
    with socket.socket(socket.AF_UNIX) as peer:
        peer.settimeout(3)
        peer.connect(str(path))
        peer.sendall(b'{"op":"targets"}\n')
        with peer.makefile("rb") as response:
            assert json.loads(response.readline()) == {"value": []}
    subprocess.run([
        sys.executable, "-c",
        "import socket, sys\n"
        "with socket.socket(socket.AF_UNIX) as peer:\n"
        "    peer.settimeout(3)\n"
        "    peer.connect(sys.argv[1])\n"
        "    try:\n"
        "        peer.sendall(b'{\"op\":\"targets\"}\\n')\n"
        "        assert peer.recv(512) == b''\n"
        "    except (BrokenPipeError, ConnectionResetError):\n"
        "        pass\n",
        str(path),
    ], check=True, timeout=6)
    assert path.stat().st_mode & 0o777 == 0o600
    print("Verified the native companion starts, requires the configured peer PID, and has no target before selection.")


class Gateway(Handler):
    def do_POST(self):
        if self.path != "/v1/chat/completions":
            return self.reply({"error": "Unexpected fixture request"}, 404)
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = data["messages"]
        if self.server.safety is not None and messages[1]["content"].startswith(PREFIX):
            return self.reply(safety_reply(messages, self.server.safety))
        if messages[1]["content"] != COMPUTER:
            return self.reply({"error": "Use the sample prompt printed by the demo"}, 400)
        tools = {tool["function"]["name"] for tool in data["tools"]}
        assert tools == {"computer_observe", "computer_propose", "computer_stop"}
        response = computer_reply(messages, with_click=self.server.android)
        verify = "verify-save" if self.server.android else "verify-window"
        expected = "Practice note saved" if self.server.android else PRACTICE_NOTE
        if messages[-1].get("tool_call_id") == verify:
            observed = json.loads(messages[-1]["content"])
            if observed["ok"] and any(
                element.get("value") == expected for element in observed["value"]["elements"]
            ):
                self.server.confirmed.set()
        return self.reply(response)


def demo(args, root, stack):
    gateway = ThreadingHTTPServer(("127.0.0.1", 0), Gateway)
    gateway.confirmed = Event()
    gateway.android = args.android_pairing_file is not None
    gateway.safety = set() if args.safety_checks else None
    stack.callback(gateway.server_close)
    Thread(target=gateway.serve_forever, daemon=True).start()
    stack.callback(gateway.shutdown)
    token = secrets.token_hex(32)
    control_socket = root / "control.sock"
    env = {
        **{key: value for key, value in os.environ.items() if not key.startswith(("BURMALDA_", "OTEL_"))},
        "BURMALDA_API_TOKEN": token,
        "BURMALDA_BIND": "127.0.0.1:0",
        "BURMALDA_DB": str(root / "agent.sqlite3"),
        "BURMALDA_GATEWAY_URL": f"http://127.0.0.1:{gateway.server_port}/v1",
        "BURMALDA_MODEL": "native-fixture",
        "BURMALDA_GATEWAY_KEY": "native-fixture",
    }
    if args.desktop_companion:
        env["BURMALDA_DESKTOP_COMPANION"] = json.dumps(args.desktop_companion)
    else:
        env["BURMALDA_MAC_CONTROL_SOCKET"] = str(control_socket)
    log_path = root / "agent.log"
    log = stack.enter_context(log_path.open("wb"))
    agent = subprocess.Popen([str(args.agent.resolve(strict=True))], env=env, stdout=log, stderr=log)
    stack.callback(kill, agent)

    def address():
        for line in log_path.read_text(encoding="utf-8").splitlines():
            try:
                fields = json.loads(line).get("fields", {})
            except json.JSONDecodeError:
                continue
            if "address" in fields:
                return fields["address"]
        if agent.poll() is not None:
            raise RuntimeError("The native backend exited before binding")
        return None

    origin = "http://" + wait_for(address, "native loopback backend")
    if not args.desktop_companion:
        subprocess.run(["open", "-n", str((args.apps / "Adlamrub Practice Form.app").resolve(strict=True))], check=True)
        subprocess.run([
            "open", "-n", str((args.apps / "Adlamrub Computer Control.app").resolve(strict=True)),
            "--args", "--socket", str(control_socket), "--agent-pid", str(agent.pid),
        ], check=True)
        wait_for(control_socket.exists, "companion socket")
    if args.gui:
        gui = subprocess.Popen([str(args.gui.resolve(strict=True))])
        stack.callback(kill, gui)

    def api(path, body=None, headers=None, expected=200):
        data = json.dumps(body).encode() if body is not None else None
        request = Request(origin + "/v1" + path, data=data, headers={
            "Authorization": "Bearer " + token, "Content-Type": "application/json", **(headers or {}),
        })
        try:
            with urlopen(request, timeout=8) as response:
                assert response.status == expected
                return json.load(response)
        except HTTPError as error:
            problem = json.load(error)
            assert error.code == expected, (error.code, problem)
            return problem

    if args.safety_checks:
        print("Select the practice form in the system picker. Keep its note empty for the safety checks.", flush=True)
    elif not args.approve_emulator_fixture:
        print("Select the practice form in the system picker and keep it visible.")
        print(f"In the Adlamrub GUI, connect to {origin} with this temporary demo token:")
        print(token)
        print("Create a session, refresh, and select Adlamrub Practice Form under Computer-use target.")
        print(f"Submit: {COMPUTER}")
        print(f'Review and approve the text entry "{PRACTICE_NOTE}".', flush=True)
        if gateway.android:
            print("Review and approve the separate tap on Save practice note.", flush=True)
    prior = None

    def settled_target():
        nonlocal prior
        targets = api("/control/targets")
        candidate = targets[0] if len(targets) == 1 else None
        stable = candidate if gateway.android and prior == candidate else None
        prior = candidate
        return stable if gateway.android else candidate

    target = wait_for(settled_target, "picker and real window capture", timeout=300)
    assert not target["simulated"] and target["window_label"].startswith("Adlamrub Practice Form")
    if args.safety_checks:
        android = AndroidWitness(args.adb, args.android_serial) if args.approve_emulator_fixture else None
        run_safety_checks(api, target, gateway.safety, android=android, desktop_owner_loss=args.owner_loss)
        return
    if args.approve_emulator_fixture:
        print("Verified the consented Android practice window. Exercising the two exact approvals.", flush=True)
        approve_emulator_fixture(api, target)

    def final_run():
        for session in api("/sessions")["items"]:
            for run in api(f"/sessions/{session['id']}/runs")["items"]:
                if run["input"] == COMPUTER and run["status"] in {"succeeded", "failed", "cancelled"}:
                    return run
        return None

    result = wait_for(final_run, "owner approval and re-observation", timeout=125)
    assert gateway.confirmed.is_set(), "The second window observation did not verify the approved value"
    expected = "2 computer inputs were applied." if gateway.android else "One computer input was applied."
    assert result["status"] == "succeeded" and result["output"] == expected, result
    print("Verified approved text and tap using Android Accessibility readback." if gateway.android
          else "Verified the approved text through a second real Accessibility observation.")


def approve_emulator_fixture(api, target):
    session = api("/sessions", {"title": "Android practice approvals"}, {
        "Idempotency-Key": secrets.token_hex(16),
    }, expected=201)
    proof = {"X-Burmalda-Control-Token": secrets.token_hex(32)}
    run = api(f"/sessions/{session['id']}/computer-runs", {
        "input": COMPUTER, "channel": "api",
        "selection": {key: target[key] for key in ("device_id", "target_id")},
    }, {**proof, "Idempotency-Key": secrets.token_hex(16)}, expected=202)
    route = f"/runs/{run['run']['id']}/approvals"
    for label, action in (
        ("Practice note", {"kind": "type_text", "text": PRACTICE_NOTE}),
        ("Save practice note", {"kind": "click"}),
    ):
        def pending():
            return next((item for item in api(route, headers=proof) if item["status"] == "pending"), None)

        item = wait_for(pending, f"exact Android review for {label}")
        assert item["action"]["target"] == target and item["action"]["element"]["label"] == label
        assert item["action"]["proposal"]["input"] == action
        path = f"{route}/{item['id']}"
        api(path, {"decision": "approve"}, {"X-Burmalda-Control-Token": "0" * 64}, expected=403)
        api(path, {"decision": "approve"}, proof)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agent", type=Path, default=Path(
        "target/debug/burmalda-agent.exe" if sys.platform == "win32" else "target/debug/burmalda-agent",
    ))
    parser.add_argument("--apps", type=Path, default=Path("target/macos-control"))
    parser.add_argument("--gui", type=Path, help="Launch an ordinary Tauri desktop build for approval.")
    parser.add_argument("--check-startup", action="store_true", help="Check the native socket without requesting OS permissions.")
    parser.add_argument("--desktop-companion", type=json.loads, help="Windows or Linux companion command as a JSON array.")
    parser.add_argument("--android-pairing-file", type=Path, help="Temporary file containing the token shown by the Android course app.")
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--android-serial")
    parser.add_argument("--approve-emulator-fixture", action="store_true",
                        help="Exercise exact owner approvals through the API on a disposable Android emulator.")
    parser.add_argument("--safety-checks", action="store_true",
                        help="Run negative checks against the real practice fixture.")
    parser.add_argument("--owner-loss", choices=("window", "revoke"),
                        help="Add an operator-driven desktop window or permission change.")
    args = parser.parse_args()
    if args.safety_checks and args.check_startup:
        parser.error("Choose startup checks or the native fixture safety checks.")
    if args.owner_loss and (not args.safety_checks or args.android_pairing_file):
        parser.error("Use --owner-loss with desktop --safety-checks.")
    if args.android_pairing_file is not None:
        if not args.android_serial or args.check_startup or args.desktop_companion is not None:
            parser.error("An Android demo requires --android-serial and the Android pairing file.")
    elif args.desktop_companion is not None:
        if (sys.platform not in ("darwin", "linux", "win32") or args.check_startup or not isinstance(args.desktop_companion, list)
                or not args.desktop_companion or not all(isinstance(piece, str) for piece in args.desktop_companion)
                or not Path(args.desktop_companion[0]).is_absolute()):
            parser.error("Use an absolute desktop companion command as a JSON array.")
    elif sys.platform != "darwin":
        parser.error("Specify --desktop-companion on Windows or Linux.")
    temp_dir = "/tmp" if sys.platform == "darwin" else None
    with tempfile.TemporaryDirectory(prefix="burmalda-native-", dir=temp_dir) as directory, ExitStack() as stack:
        if args.approve_emulator_fixture:
            if not args.android_pairing_file or not args.android_serial.startswith("emulator-"):
                parser.error("Automated approvals are only available for the disposable Android emulator demo.")
            emulator = subprocess.run(
                [args.adb, "-s", args.android_serial, "shell", "getprop", "ro.kernel.qemu"],
                check=True, capture_output=True, text=True, timeout=10,
            )
            if emulator.stdout.strip() != "1":
                parser.error("Use a local Android emulator for automated approvals.")
        if args.android_pairing_file is not None:
            directory_path = Path(__file__).resolve().parents[1] / "apps" / "burmalda-android-control"
            sys.path.insert(0, str(directory_path))
            from android_link import forward, pairing_token

            args.android_pairing_file = args.android_pairing_file.resolve(strict=True)
            port = stack.enter_context(forward(args.adb, args.android_serial, pairing_token(args.android_pairing_file)))
            args.desktop_companion = [
                sys.executable, "-B", str(directory_path / "android_link.py"),
                "--port", str(port), "--pairing-file", str(args.android_pairing_file),
            ]
        run = check_startup if args.check_startup else demo
        run(args, Path(directory), stack)


if __name__ == "__main__":
    main()
