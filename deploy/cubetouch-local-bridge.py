"""Serve one authenticated, approved press against a provisioned macOS Fingerbot."""

import argparse
import hmac
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from uuid import UUID


class Bridge(HTTPServer):
    def __init__(self, port, runner, token, entity, credentials):
        super().__init__(("127.0.0.1", port), Handler)
        self.runner = runner
        self.authorization = "Bearer " + token
        self.entity = entity
        self.credentials = credentials

    def get_request(self):
        connection, address = super().get_request()
        connection.settimeout(3)
        return connection, address


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/api/services/button/press":
            self.reply(404, "unknown_route")
            return
        authorization = self.headers.get_all("Authorization", [])
        if len(authorization) != 1 or not hmac.compare_digest(authorization[0].encode(), self.server.authorization.encode()):
            self.reply(401, "invalid_bridge_token")
            return
        lengths = self.headers.get_all("Content-Length", [])
        if (len(lengths) != 1 or not re.fullmatch(r"[1-9][0-9]{0,2}", lengths[0]) or int(lengths[0]) > 256
                or self.headers.get("Transfer-Encoding") is not None or self.headers.get_content_type() != "application/json"):
            self.reply(400, "invalid_request")
            return
        try:
            body = json.loads(self.rfile.read(int(lengths[0])))
        except (ValueError, OSError):
            self.reply(400, "invalid_request")
            return
        if body != {"entity_id": self.server.entity}:
            self.reply(400, "unexpected_button")
            return

        # HTTPServer dispatches requests in sequence. Consume before invoking Bluetooth.
        credentials = self.server.credentials
        if credentials is None:
            self.reply(409, "press_already_consumed")
            return
        self.server.credentials = None
        try:
            result = subprocess.run([self.server.runner, "--press"], input=credentials, stdout=subprocess.PIPE,
                                    stderr=subprocess.DEVNULL, timeout=24, check=False)
        except (OSError, subprocess.TimeoutExpired):
            print("Fingerbot press outcome unconfirmed", flush=True)
            self.reply(502, "press_unconfirmed")
            return
        if result.returncode == 17:
            print("Fingerbot is outside push mode. No press sent.", flush=True)
            self.reply(409, "push_mode_required")
            return
        if result.returncode != 0:
            print(f"Fingerbot did not acknowledge a press (native status {result.returncode})", flush=True)
            self.reply(502, "press_unconfirmed")
            return
        try:
            status = json.loads(result.stdout)
            if len(result.stdout) > 1024 or status.get("acknowledged") is not True:
                raise ValueError("Unconfirmed native outcome")
            fields = ("trigger_before", "trigger_requested", "trigger_reported_after", "requested_trigger_reported")
            observation = {field: status[field] for field in fields if type(status.get(field)) is bool}
        except (ValueError, AttributeError):
            self.reply(502, "press_unconfirmed")
            return
        print("Fingerbot acknowledged one press. Trigger report " + json.dumps(observation), flush=True)
        self.reply(200, "acknowledged", **observation)

    def reply(self, code, status, **observation):
        payload = json.dumps({"status": status, **observation}).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_):
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runner", required=True, type=Path)
    parser.add_argument("--entity", default="button.fingerbot")
    parser.add_argument("--port", type=int, default=0)
    args = parser.parse_args()
    token = os.environ.get("BURMALDA_CUBETOUCH_BRIDGE_TOKEN", "")
    if not re.fullmatch(r"[!-~]{32,256}", token) or not re.fullmatch(r"button\.[a-z0-9_]{1,100}", args.entity):
        parser.error("Supply a private bridge token of at least 32 characters and one button entity.")
    runner = args.runner.resolve(strict=True)
    if not runner.is_file() or not os.access(runner, os.X_OK):
        parser.error("Supply the built macOS Fingerbot executable.")
    credentials = sys.stdin.buffer.read(4097)
    if not 0 < len(credentials) <= 4096:
        parser.error("Pass one bounded Tuya credentials JSON object on stdin.")
    try:
        UUID(json.loads(credentials)["peripheralId"])
    except (TypeError, ValueError, KeyError, AttributeError):
        parser.error("Include the peripheralId printed by the read-only Bluetooth probe.")
    with Bridge(args.port, runner, token, args.entity, credentials) as bridge:
        del credentials
        print(f"CubeTouch bridge listening at http://127.0.0.1:{bridge.server_port}", flush=True)
        bridge.serve_forever()


if __name__ == "__main__":
    main()
