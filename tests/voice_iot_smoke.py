"""Verify voice routing and exact CubeTouch approvals against local fixtures."""

from contextlib import ExitStack
from email import policy
from email.parser import BytesParser
import io
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import HTTPError
from urllib.request import Request, urlopen
import wave

from channels_smoke import kill, wait_for


def recording():
    data = io.BytesIO()
    with wave.open(data, "wb") as audio:
        audio.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
        audio.writeframes(b"\x02\x00" * 160_000)
    return data.getvalue()


class Fixture(BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        if self.path == "/v1/audio/transcriptions":
            assert self.headers["Authorization"] == "Bearer fixture-gateway"
            content_type = self.headers["Content-Type"].encode()
            multipart = BytesParser(policy=policy.default).parsebytes(b"Content-Type: " + content_type + b"\r\n\r\n" + body)
            parts = {part.get_param("name", header="content-disposition"): part for part in multipart.iter_parts()}
            assert parts["model"].get_content() == "adlamrub-transcribe"
            assert parts["file"].get_payload(decode=True) == recording()
            self.server.requests.append("voice")
            result = {"text": "  ActivateCubeTouch\tthen PressFingerbotOnce.  "}
        elif self.path == "/api/services/button/press":
            assert self.headers["Authorization"] == "Bearer fixture-bridge"
            assert json.loads(body) == {"entity_id": "button.course_cubetouch"}
            self.server.requests.append("press")
            result = {"status": "acknowledged", "trigger_reported_after": True, "requested_trigger_reported": True}
        elif self.path in ("/api/services/light/turn_on", "/api/services/light/turn_off"):
            assert self.headers["Authorization"] == "Bearer fixture-light"
            assert json.loads(body) == {"entity_id": "light.course_fixture"}
            self.server.requests.append(self.path.rsplit("/", 1)[-1])
            result = []
        elif self.path == "/v1/chat/completions":
            request = json.loads(body)
            messages = request["messages"]
            if messages[-1]["role"] == "tool":
                tool_result = json.loads(messages[-1]["content"])
                result = {"choices": [{"finish_reason": "stop", "message": {"content": json.dumps(tool_result)}}]}
            else:
                prompt = messages[-1]["content"]
                function = {"name": "cubetouch_press", "arguments": "{}"}
                if prompt.startswith("Turn the lights "):
                    state = "on" if prompt.endswith("on.") else "off"
                    function = {"name": "light_set", "arguments": json.dumps({"state": state})}
                if prompt in ("Press my CubeTouch once.", "Turn the lights on.", "Turn the lights off."):
                    assert function["name"] in {tool["function"]["name"] for tool in request["tools"]}
                result = {"choices": [{"finish_reason": "tool_calls", "message": {"content": None, "tool_calls": [{
                    "id": "fixture-action", "type": "function", "function": function,
                }]}}]}
        else:
            self.send_error(404)
            return
        data = json.dumps(result).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *_):
        pass


def run(stack):
    root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
    server = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Fixture))
    stack.callback(server.shutdown)
    server.requests = []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    upstream = f"http://127.0.0.1:{server.server_port}"
    token = secrets.token_urlsafe(32)
    log = stack.enter_context((root / "agent.log").open("w+"))
    binary = "adlamrub-agent.exe" if os.name == "nt" else "adlamrub-agent"
    agent = subprocess.Popen([str(Path("target/debug", binary).resolve())], stdout=log, stderr=log,
        env={**os.environ, "ADLAMRUB_BIND": "127.0.0.1:0", "ADLAMRUB_DB": str(root / "agent.sqlite"),
             "ADLAMRUB_API_TOKEN": token, "ADLAMRUB_GATEWAY_URL": upstream + "/v1",
             "ADLAMRUB_GATEWAY_KEY": "fixture-gateway", "ADLAMRUB_MODEL": "fixture", "ADLAMRUB_VOICE_ENABLED": "true",
             "ADLAMRUB_CUBETOUCH_BRIDGE_ORIGIN": upstream, "ADLAMRUB_CUBETOUCH_BRIDGE_TOKEN": "fixture-bridge",
             "ADLAMRUB_CUBETOUCH_ENTITY": "button.course_cubetouch", "ADLAMRUB_CUBETOUCH_LABEL": "Course CubeTouch",
             "ADLAMRUB_LIGHT_BRIDGE_ORIGIN": upstream, "ADLAMRUB_LIGHT_BRIDGE_TOKEN": "fixture-light",
             "ADLAMRUB_LIGHT_ENTITY": "light.course_fixture"})
    stack.callback(kill, agent)

    def location():
        for line in (root / "agent.log").read_text().splitlines():
            fields = json.loads(line).get("fields", {})
            if fields.get("address"):
                return "http://" + fields["address"] + "/v1"
        if agent.poll() is not None:
            raise AssertionError("The test backend exited")
        return None

    origin = wait_for(location, "voice and IoT backend")

    def api(path, body=None, status=200, *, mime="application/json", authorized=True, **headers):
        if authorized:
            headers["Authorization"] = "Bearer " + token
        if body is not None and not isinstance(body, bytes):
            body = json.dumps(body).encode()
        req = Request(origin + path, data=body, headers={"Content-Type": mime, **headers})
        try:
            with urlopen(req, timeout=5) as response:
                assert response.status == status
                return json.load(response)
        except HTTPError as error:
            assert error.code == status, (error.code, error.read())
            return json.load(error)

    path = "/audio/transcriptions"
    api(path, authorized=False, status=401)
    assert api(path) is True
    assert api("/integrations/cubetouch") is True
    api(path, b"not audio", status=415)
    api(path, b"not audio", mime="audio/wav", status=400)
    assert server.requests == []
    assert api(path, recording(), mime="audio/wav") == {"text": "Activate CubeTouch then Press Fingerbot Once."}
    assert api("/sessions")["items"] == []

    session = api("/sessions", {"title": "Fixture"}, status=201, **{"Idempotency-Key": "fixture-session"})
    scenarios = (
        ("without-scope", None, None, None),
        ("explicit-press", "cubetouch", "deny", None),
        ("Press my CubeTouch once.", "ask", "approve", None),
        ("Turn the lights on.", "ask", "deny", "on"),
        ("Turn the lights off.", "ask", "approve", "off"),
    )
    expected_requests = ["voice"]
    for index, (prompt, access, decision, light_state) in enumerate(scenarios):
        headers = {"Idempotency-Key": f"fixture-action-{index}"}
        if access:
            headers["X-Adlamrub-Tool-Access"] = access
        started = api(f"/sessions/{session['id']}/runs", {"input": prompt, "channel": "api"}, status=202, **headers)
        route = f"/runs/{started['id']}"
        if decision:
            approval, = wait_for(lambda: api(route + "/approvals"), f"{prompt} review")
            assert approval["status"] == "pending"
            expected = ({"kind": "light_set", "bridge_origin": upstream, "device_label": "Home Assistant light",
                         "entity_id": "light.course_fixture", "state": light_state} if light_state else
                        {"kind": "cube_touch_press", "bridge_origin": upstream,
                         "device_label": "Course CubeTouch", "entity_id": "button.course_cubetouch"})
            assert approval["action"] == expected
            assert server.requests == expected_requests
            api(route + "/approvals/" + approval["id"], {"decision": decision})
        def finished():
            value = api(route)
            return value if value["status"] in ("succeeded", "failed", "cancelled") else None
        result = wait_for(finished, prompt)
        assert result["status"] == "succeeded", result
        tool = json.loads(result["output"])
        assert tool["ok"] == (decision == "approve")
        if decision == "approve":
            if light_state:
                assert tool["value"]["requested_state"] == light_state
                expected_requests.append("turn_" + light_state)
            else:
                assert tool["value"] == {
                    "status": "device_acknowledged", "device": "Course CubeTouch",
                    "reported_trigger_state": True, "requested_trigger_reported": True,
                    "physical_movement_verified": False,
                }
                expected_requests.append("press")
        assert server.requests == expected_requests
    print("Verified voice routing and one-time CubeTouch and light approval with fixture bridges.")


if __name__ == "__main__":
    with ExitStack() as stack:
        run(stack)
