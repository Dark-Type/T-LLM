#!/usr/bin/env python3
"""Exercise real sandbox containers through the agent's v1 API and MCP."""

import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import URLError
from urllib.request import Request, urlopen
from uuid import uuid4


TOKEN = "sandbox-smoke-owner-token-keep-local"
RUNNER_TOKEN = "sandbox-smoke-runner-token-keep-local"
PREFIX = "mcp__workspace__"
RUST_SOURCE = 'fn main() { println!("Hello!"); }\n'


def tool(call_id, tool_name, **arguments):
    return {
        "id": call_id,
        "type": "function",
        "function": {"name": PREFIX + tool_name, "arguments": json.dumps(arguments)},
    }


class ScriptedGateway(BaseHTTPRequestHandler):
    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        try:
            calls, answer = next_turn(request)
            message = {"role": "assistant", "content": answer}
            if calls:
                message["tool_calls"] = calls
            response = {"choices": [{
                "finish_reason": "tool_calls" if calls else "stop", "message": message
            }]}
            status = 200
        except (AssertionError, KeyError, StopIteration) as error:
            print(f"Gateway assertion failed: {error}", flush=True)
            response, status = {"error": {"message": str(error)}}, 400
        body = json.dumps(response).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def next_turn(request):
    names = {item["function"]["name"] for item in request["tools"]}
    results = {
        message["tool_call_id"]: json.loads(message["content"])
        for message in request["messages"] if message["role"] == "tool"
    }
    user = next(message["content"] for message in reversed(request["messages"]) if message["role"] == "user")
    if user.startswith("Check secret filtering."):
        assert user == "Check secret filtering. API_KEY=[REDACTED]", user
        return [], "Secret masked."
    if user == "Save a Rust program on my desktop.":
        assert "request_local_file_save" in names
        if "save" in results:
            assert results["save"]["ok"], results
            return [], "Saved."
        return [{"id": "save", "type": "function", "function": {
            "name": "request_local_file_save",
            "arguments": json.dumps({"folder": "~/Desktop", "name": "fixture.rs", "text": RUST_SOURCE}),
        }}], None
    if user == "Can you compile it?":
        assert PREFIX + "compile_saved_rust" in names
        if "compile" not in results:
            return [tool("compile", "compile_saved_rust")], None
        result = results["compile"]
        assert result["ok"] and result["value"]["structured_content"]["exit_code"] == 0, result
        return [], "Rust compilation passed."
    if user == "Check default workspace access.":
        assert names == {"clock_utc"}, names
        if "blocked" not in results:
            return [tool("blocked", "write_text", path="permission-probe.txt", text="fixture", expected_sha256=None)], None
        assert results["blocked"]["error"]["code"] == "unknown_tool", results
        return [], "Workspace access denied."
    if user in {"Deny the workspace edit.", "Change the file before approval."}:
        if "edit" not in results:
            return [tool("edit", "write_text", path="app/value.txt", text="99\n",
                         expected_sha256=hashlib.sha256(b"0\n").hexdigest())], None
        wanted = "approval_denied" if user.startswith("Deny") else "mcp_tool_error"
        assert results["edit"]["error"]["code"] == wanted, results
        if wanted == "mcp_tool_error":
            assert "workspace_conflict" in results["edit"]["error"]["message"], results
        return [], "Edit did not execute."
    assert "clock_utc" in names and PREFIX + "run_shell" in names, names

    def value(call_id):
        result = results[call_id]
        assert result["ok"], result
        return result["value"]["structured_content"]

    def rejected(call_id, code):
        result = results[call_id]
        assert not result["ok"] and code in result["error"]["message"], result

    if "tree" not in results:
        return [
            tool("tree", "tree", path=".", depth=2),
            tool("rules", "instructions", path="app/value.txt"),
            tool("skills", "skills_list"),
            tool("read", "read_text", path="app/value.txt"),
        ], None
    if "skill" not in results:
        app = next(item for item in value("tree")["entries"] if item["name"] == "app")
        assert any(child["name"] == "value.txt" for child in app["children"]), app
        rules = value("rules")["entries"]
        assert [rule["path"] for rule in rules] == ["AGENTS.md", "app/AGENTS.md"], rules
        assert "42" in rules[-1]["text"] and "0" in rules[0]["text"], rules
        assert "Private skill body" not in json.dumps(value("skills"))
        assert value("skills")["skills"][0]["name"] == "verify-value"
        assert value("read")["text"] == "0\n"
        return [
            tool("skill", "skill_activate", name="verify-value"),
            tool("traversal", "read_text", path="../outside.txt"),
            tool("symlink", "read_text", path="escape.txt"),
        ], None
    if "write" not in results:
        assert "Private skill body" in value("skill")["instructions"]
        rejected("traversal", "workspace_invalid_path")
        rejected("symlink", "workspace_invalid_path")
        return [tool("write", "write_text", path="app/value.txt", text="42\n",
                     expected_sha256=value("read")["sha256"])], None
    if "test" not in results:
        assert value("write")["sha256"] == hashlib.sha256(b"42\n").hexdigest()
        return [
            tool("test", "run_shell", command="bash tests/check.sh"),
            tool("deadline", "run_shell", command="sleep 5", timeout_seconds=1),
            tool("output", "run_shell", command="head -c 6000 /dev/zero"),
            tool("after", "run_shell", command="printf continued"),
        ], None
    assert value("test")["exit_code"] == 0, value("test")
    assert value("test")["stdout"] == "fixture passed\n", value("test")
    rejected("deadline", "sandbox_timeout")
    rejected("output", "sandbox_output_limit")
    assert value("after")["stdout"] == "continued", value("after")
    return [], "Workspace fixture passed."


def fixture(root):
    path = root / "workspace"
    (path / "app").mkdir(parents=True)
    (path / "tests").mkdir()
    skill = path / ".agents" / "skills" / "verify-value"
    skill.mkdir(parents=True)
    (path / "AGENTS.md").write_text("Default fixture value is 0.\n")
    (path / "app" / "AGENTS.md").write_text("For app fixtures, the target value is 42.\n")
    (path / "app" / "value.txt").write_text("0\n")
    (skill / "SKILL.md").write_text(
        "---\nname: verify-value\ndescription: Verify the fixture value.\n---\n"
        "Private skill body. Run bash tests/check.sh after editing.\n"
    )
    (path / "tests" / "check.sh").write_text(
        'set -eu\n[ "$(cat app/value.txt)" = 42 ]\n[ "$(id -u)" != 0 ]\n'
        'test ! -S /var/run/docker.sock\ntest ! -v ADLAMRUB_SANDBOX_TOKEN\n'
        'test ! -v ADLAMRUB_API_TOKEN\n'
        'if (printf probe > app/shell-write-probe) 2>/dev/null; then exit 1; fi\n'
        'if (printf outside > /sandbox-write-probe) 2>/dev/null; then exit 1; fi\n'
        "awk 'NR > 1 { exit 1 }' /proc/net/route\nprintf 'fixture passed\\n'\n"
    )
    secret = root / "outside.txt"
    secret.write_text("outside the fixture workspace\n")
    (path / "escape.txt").symlink_to(secret)
    return path


def docker(*args):
    return subprocess.run(["docker", *args], check=True, text=True, capture_output=True, timeout=15).stdout


def ready(url):
    for _ in range(50):
        try:
            with urlopen(url, timeout=0.5):
                return
        except (URLError, TimeoutError, ConnectionError):
            time.sleep(0.1)
    raise AssertionError(f"Service did not start at {url}")


def api(origin, path, data=None, access=None):
    headers = {"Authorization": "Bearer " + TOKEN}
    payload = None
    if data is not None:
        headers.update({"Content-Type": "application/json", "Idempotency-Key": str(uuid4())})
        payload = json.dumps(data).encode()
    if access:
        headers["X-Adlamrub-Tool-Access"] = access
    with urlopen(Request(origin + path, payload, headers), timeout=5) as response:
        return json.load(response)


def smoke(root, gateway):
    workspace = fixture(root)
    runner = "adlamrub-sandbox-smoke-" + uuid4().hex
    image = os.getenv("SANDBOX_TEST_IMAGE", "adlamrub-sandbox:local")
    compiler = os.getenv("SANDBOX_TEST_RUST_IMAGE", "")
    docker("run", "--rm", "-d", "--name", runner, "-p", "127.0.0.1::8090",
           "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges:true",
           "--mount", "type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock,readonly",
           "-e", f"ADLAMRUB_SANDBOX_WORKSPACE={workspace}",
           "-e", f"ADLAMRUB_SANDBOX_UID={os.getuid()}",
           "-e", f"ADLAMRUB_SANDBOX_GID={os.getgid()}",
           "-e", f"ADLAMRUB_SANDBOX_TOKEN={RUNNER_TOKEN}",
           "-e", f"ADLAMRUB_SANDBOX_RUST_IMAGE={compiler}",
           "-e", f"ADLAMRUB_SANDBOX_IMAGE={image}", image)
    agent = None
    try:
        runner_origin = "http://" + docker("port", runner, "8090/tcp").strip()
        ready(runner_origin + "/healthz")
        with socket.socket() as socket_reservation:
            socket_reservation.bind(("127.0.0.1", 0))
            agent_port = socket_reservation.getsockname()[1]
        env = {
            **os.environ,
            "ADLAMRUB_API_TOKEN": TOKEN,
            "ADLAMRUB_GATEWAY_URL": f"http://127.0.0.1:{gateway.server_port}/v1",
            "ADLAMRUB_GATEWAY_KEY": "test-gateway-key",
            "ADLAMRUB_MODEL": "workspace-test",
            "ADLAMRUB_BIND": f"127.0.0.1:{agent_port}",
            "ADLAMRUB_DB": str(root / "test.sqlite3"),
            "ADLAMRUB_SANDBOX_MCP_URL": runner_origin + "/mcp",
            "ADLAMRUB_SANDBOX_TOKEN": RUNNER_TOKEN,
            "ADLAMRUB_MCP_SERVERS": "[]",
        }
        log_path = root / "agent.log"
        with log_path.open("w") as log:
            agent = subprocess.Popen(["target/debug/adlamrub-agent"], env=env, stderr=log)
        origin = f"http://127.0.0.1:{agent_port}"
        ready(origin + "/healthz")
        def check_run(title, text, answer, access=None, review=None):
            session = api(origin, "/v1/sessions", {"title": title})
            run = api(origin, f"/v1/sessions/{session['id']}/runs",
                      {"channel": "api", "input": text}, access=access)
            end = time.monotonic() + 90
            while run["status"] in {"queued", "running", "cancelling"} and time.monotonic() < end:
                time.sleep(0.1)
                run = api(origin, f"/v1/runs/{run['id']}")
                if run["status"] == "running":
                    for approval in api(origin, f"/v1/runs/{run['id']}/approvals"):
                        if approval["status"] != "pending":
                            continue
                        assert review is not None, approval
                        decision = review(approval["action"])
                        path = f"/v1/runs/{run['id']}/approvals/{approval['id']}"
                        response = api(origin, path, {"decision": decision})
                        assert response["status"] in {"approved", "denied", "consumed"}, response
            assert run["status"] == "succeeded" and run["output"] == answer, run

        check_run("Safe default", "Check default workspace access.", "Workspace access denied.")
        check_run("Secret masking", "Check secret filtering. API_KEY=synthetic-key-for-ci", "Secret masked.")
        assert not (workspace / "permission-probe.txt").exists()

        def review_edit(action):
            assert action["kind"] == "file_edit" and action["path"] == "app/value.txt", action
            assert action["before"] == "0\n" and action["after"] == "99\n", action
            assert (workspace / "app/value.txt").read_text() == "0\n"

        def deny(action):
            review_edit(action)
            return "deny"

        def make_stale(action):
            review_edit(action)
            (workspace / "app/value.txt").write_text("Owner's newer text\n")
            return "approve"

        check_run("Deny fixture", "Deny the workspace edit.", "Edit did not execute.", "workspace-write", deny)
        assert (workspace / "app/value.txt").read_text() == "0\n"
        check_run("Stale fixture", "Change the file before approval.", "Edit did not execute.", "workspace-write", make_stale)
        assert (workspace / "app/value.txt").read_text() == "Owner's newer text\n"
        (workspace / "app/value.txt").write_text("0\n")

        def approve(action):
            if action["kind"] == "file_edit":
                assert action["before"] == "0\n" and action["after"] == "42\n", action
                assert (workspace / "app/value.txt").read_text() == "0\n"
            else:
                assert action["kind"] == "shell_command" and action["cwd"] == "." and action["network"] == "none", action
                assert action["command"] in {"bash tests/check.sh", "sleep 5", "head -c 6000 /dev/zero", "printf continued"}, action
                assert (workspace / "app/value.txt").read_text() == "42\n"
            return "approve"

        check_run("Sandbox smoke", "Update the fixture following workspace instructions.", "Workspace fixture passed.",
                  access="workspace-read,workspace-write,workspace-shell", review=approve)
        assert not (workspace / "app" / "shell-write-probe").exists()
        assert (workspace / "app" / "value.txt").read_text() == "42\n"
        assert (root / "outside.txt").read_text() == "outside the fixture workspace\n"
        if compiler:
            session = api(origin, "/v1/sessions", {"title": "Saved Rust fixture"})

            def submit(text):
                return api(origin, f"/v1/sessions/{session['id']}/runs",
                           {"channel": "desktop", "input": text}, access="ask")

            def wait(run, fetch):
                base = f"/v1/runs/{run['id']}"
                end = time.monotonic() + 30
                while time.monotonic() < end:
                    result = fetch(base)
                    if result:
                        return result
                    time.sleep(0.1)
                raise AssertionError(api(origin, base))

            def pending(base):
                return next((item for item in api(origin, base + "/approvals")
                             if item["status"] == "pending"), None)

            def completed(base):
                state = api(origin, base)
                return state if state["status"] in {"succeeded", "failed", "cancelled"} else None

            save = submit("Save a Rust program on my desktop.")
            approval = wait(save, pending)
            path = f"/v1/runs/{save['id']}/approvals/{approval['id']}/local-file"
            claim = api(origin, path + "/claim", {})
            assert claim["file"]["text"] == RUST_SOURCE
            (root / "fixture.rs").write_text(claim["file"]["text"])
            assert api(origin, path + "/result", {"lease": claim["lease"], "outcome": "saved"})
            assert wait(save, completed)["output"] == "Saved."

            job = submit("Can you compile it?")
            approval = wait(job, pending)
            action = approval["action"]
            assert action["tool"] == "compile_saved_rust"
            assert action["arguments"]["file"] == claim["file"] and action["arguments"]["network"] == "none"
            api(origin, f"/v1/runs/{job['id']}/approvals/{approval['id']}", {"decision": "approve"})
            assert wait(job, completed)["output"] == "Rust compilation passed."
            print("Passed follow-up compilation of the exact approved Rust source in Docker.")
        print("Passed review, denial, stale edit rejection, atomic edit, sandboxed tests, path rejection, deadline, and output bounds.")
    except BaseException:
        print(docker("logs", runner))
        if (root / "agent.log").exists():
            print((root / "agent.log").read_text())
        raise
    finally:
        if agent is not None:
            agent.terminate()
            agent.wait(timeout=5)
        docker("rm", "-f", runner)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory, ThreadingHTTPServer(("127.0.0.1", 0), ScriptedGateway) as gateway:
        threading.Thread(target=gateway.serve_forever, daemon=True).start()
        try:
            smoke(Path(directory).resolve(), gateway)
        finally:
            gateway.shutdown()
