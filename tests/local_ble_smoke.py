"""Check name-only model routing and exact approvals with a local driver fixture."""
import json
import os
import subprocess
import sys
import tempfile
import threading
from functools import partial
from http.server import ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError

from sandbox_smoke import ScriptedGateway, api, ready
from channels_smoke import wait_for

BUTTON = "a96f8795-cb89-4a15-994c-47a030519514"
LOCK = "41438157-8297-4ef5-b427-6a5ac43f7b80"
NEW_ID = "fce7aa28-2472-4905-8499-c92e006e7df5"
RENAMED = "88332c3d-5f70-431f-92b2-5ae639046f52"


def run(directory):
    root = Path(directory)
    registrations = root / "devices.json"
    effects = root / "effects.jsonl"
    driver = root / "driver"
    devices = [
        {"id": BUTTON, "name": "Desk Button", "kind": "cubetouch"},
        {"id": LOCK, "name": "Entry Lock", "kind": "lock"},
    ]
    registrations.write_text(json.dumps(devices))
    driver.write_text(f"#!{sys.executable}\n" + """
import json, sys
from pathlib import Path
root = Path(__file__).parent
devices = json.loads((root/'devices.json').read_text())
if sys.argv[1] == '--vault-list':
    print(json.dumps(devices))
elif sys.argv[1] == '--vault-rename':
    change = json.load(sys.stdin)
    assert change['paste'] == ''
    device = next((item for item in devices if item['id'] == change['replace']), None)
    if device is None:
        sys.exit(67)
    device.update(name=change['name'], id='RENAMED_UUID')
    (root/'devices.json').write_text(json.dumps(devices))
    print(json.dumps(device))
elif sys.argv[1] == '--vault-run':
    if not any(item['id'] == sys.argv[2] for item in devices):
        sys.exit(67)
    with (root/'effects.jsonl').open('a') as effects:
        effects.write(json.dumps(sys.argv[2:])+'\\n')
    print(json.dumps({'acknowledged': True, 'requested_trigger_reported': True, 'private': 'sentinel-credential'}))
else:
    sys.exit(64)
""".replace("RENAMED_UUID", RENAMED))
    driver.chmod(0o700)
    proposed = {
        "Press Desk Button.": ["Desk Button", "press"],
        "Unlock Entry Lock.": ["Entry Lock", "unlock"],
        "Lock Entry Lock.": ["Entry Lock", "lock"],
        "Unlock Desk Button.": ["Desk Button", "unlock"],
        "Press Lights.": ["Lights", "press"],
    }
    gateway_calls = []

    def complete(request):
        serialized = json.dumps(request)
        assert all(value not in serialized for value in [BUTTON, LOCK, NEW_ID, RENAMED, "sentinel-credential"])
        messages = request["messages"]
        tail = messages[-1]
        if tail["role"] == "tool":
            return [], tail["content"]
        gateway_calls.append(tail["content"])
        named = next(item["function"] for item in request["tools"] if item["function"]["name"] == "ble_device_action")
        assert "Entry Lock" in named["parameters"]["properties"]["name"]["enum"]
        assert {item["function"]["name"] for item in request["tools"]} >= {
            "clock_utc", "ble_device_action", "ble_rename_device", "ble_request_device_credentials",
        }
        text = tail["content"]
        if text == "Rename Desk Button to Lights.":
            tool, arguments = "ble_rename_device", {"name": "Desk Button", "new_name": "Lights"}
        elif text == "Update the credentials for Lights.":
            tool, arguments = "ble_request_device_credentials", {"name": "Lights"}
        else:
            name, action = proposed[text]
            assert name in named["parameters"]["properties"]["name"]["enum"]
            tool, arguments = "ble_device_action", {"name": name, "action": action}
        call = {"id": "named-ble", "type": "function", "function": {
            "name": tool, "arguments": json.dumps(arguments),
        }}
        return [call], None

    import sandbox_smoke
    sandbox_smoke.next_turn = complete
    with ThreadingHTTPServer(("127.0.0.1", 0), ScriptedGateway) as gateway:
        threading.Thread(target=gateway.serve_forever, daemon=True).start()
        env = {key: value for key, value in os.environ.items() if not key.startswith("ADLAMRUB_")}
        env.update(ADLAMRUB_API_TOKEN=sandbox_smoke.TOKEN, ADLAMRUB_DB=str(root / "assistant.sqlite"),
                   ADLAMRUB_BIND="127.0.0.1:0", ADLAMRUB_LOCAL_BLE_DRIVER=str(driver),
                   ADLAMRUB_GATEWAY_URL=f"http://127.0.0.1:{gateway.server_port}/v1",
                   ADLAMRUB_GATEWAY_KEY="fixture", ADLAMRUB_MODEL="fixture")
        log_path = root / "agent.log"
        with log_path.open("w") as log:
            binary = Path("target/debug/adlamrub-agent").resolve()
            agent = subprocess.Popen([str(binary)], env=env, stdout=log, stderr=log)
        try:
            def listen_address():
                return next((json.loads(line)["fields"]["address"]
                             for line in log_path.read_text().splitlines() if "API listening" in line), None)

            origin = "http://" + wait_for(listen_address, "local Bluetooth agent")
            ready(origin + "/healthz")
            request = partial(api, origin)
            session = request("/v1/sessions", {"title": "Named BLE fixture"})["id"]

            def submit(text):
                return "/v1/runs/" + request(f"/v1/sessions/{session}/runs",
                                             {"input": text, "channel": "desktop"}, "ask")["id"]

            def review_action(path, expected):
                approval = wait_for(lambda: next((item for item in request(path + "/approvals")
                                                  if item["status"] == "pending"), None), expected["kind"])
                assert approval["action"] == expected, approval["action"]
                return path + "/approvals/" + approval["id"]

            def await_approval(path, name, action):
                return review_action(path, {"kind": "ble_device_action", "device_name": name, "action": action})

            def result(path):
                def done():
                    run = request(path)
                    if run["status"] in ("succeeded", "failed", "cancelled"):
                        return run
                run = wait_for(done, path)
                assert run["status"] == "succeeded", run
                return json.loads(run["output"])

            try:
                submit('{"uuid":"fixture","deviceId":"fixture","localKey":"sentinel-credential"}')
            except HTTPError as error:
                assert error.code == 400
            else:
                raise AssertionError("A credential block was accepted into chat")
            assert gateway_calls == []
            invalid = result(submit("Unlock Desk Button."))
            assert invalid["error"]["code"] == "invalid_tool_arguments"
            assert not effects.exists()

            path = submit("Unlock Entry Lock.")
            review = await_approval(path, "Entry Lock", "unlock")
            request(review, {"decision": "deny"})
            assert result(path)["error"]["code"] == "approval_denied"
            assert not effects.exists()

            path = submit("Press Desk Button.")
            review = await_approval(path, "Desk Button", "press")
            assert not effects.exists()
            request(review, {"decision": "approve"})
            output = result(path)
            assert output["value"]["device"] == "Desk Button" and output["value"]["status"] == "device_acknowledged"
            assert [json.loads(line) for line in effects.read_text().splitlines()] == [[BUTTON, "press"]]

            path = submit("Lock Entry Lock.")
            review = await_approval(path, "Entry Lock", "lock")
            devices[1]["id"] = NEW_ID
            registrations.write_text(json.dumps(devices))
            request(review, {"decision": "approve"})
            assert result(path)["error"]["code"] == "ble_device_changed"
            assert [json.loads(line) for line in effects.read_text().splitlines()] == [[BUTTON, "press"]]

            path = submit("Rename Desk Button to Lights.")
            review = review_action(path, {"kind": "ble_device_rename", "device_name": "Desk Button", "new_name": "Lights"})
            assert json.loads(registrations.read_text())[0]["name"] == "Desk Button"
            request(review, {"decision": "approve"})
            assert result(path)["value"] == {"device": "Lights", "status": "renamed"}
            renamed = json.loads(registrations.read_text())[0]
            assert renamed["id"] != BUTTON

            path = submit("Update the credentials for Lights.")
            review = review_action(path, {"kind": "ble_device_credentials", "device_name": "Lights", "device_id": renamed["id"]})
            request(review, {"decision": "approve"})
            assert result(path)["value"]["status"] == "local_credentials_required"
            assert json.loads(registrations.read_text())[0] == renamed

            path = submit("Press Lights.")
            review = await_approval(path, "Lights", "press")
            request(review, {"decision": "deny"})
            assert result(path)["error"]["code"] == "approval_denied"
            assert [json.loads(line) for line in effects.read_text().splitlines()] == [[BUTTON, "press"]]
            print("Passed capability discovery, approved rename, local credential request, denial, and stale-registration rejection with simulated devices.")
        finally:
            agent.terminate()
            agent.wait(timeout=5)
            gateway.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="adlamrub-ble-") as temporary:
        run(temporary)
