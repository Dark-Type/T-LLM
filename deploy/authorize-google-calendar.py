#!/usr/bin/env python3
"""Authorize Google Calendar in the owner's browser and save a refresh token locally."""

import argparse
import base64
import hashlib
import hmac
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import secrets
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlencode, urlsplit
from urllib.request import Request, urlopen

AUTHORIZE_URL = "https://accounts.google.com/o/oauth2/v2/auth"
TOKEN_URL = "https://oauth2.googleapis.com/token"
SCOPE = "https://www.googleapis.com/auth/calendar.events.readonly"


def receive_code(client_id, verifier):
    state = secrets.token_urlsafe(32)
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode("ascii")).digest()).rstrip(b"=").decode("ascii")
    grant = {}

    class Callback(BaseHTTPRequestHandler):
        def do_GET(self):
            path = urlsplit(self.path)
            query = parse_qs(path.query)
            valid = path.path == "/oauth" and hmac.compare_digest(query.get("state", [""])[0].encode(), state.encode())
            if valid and (code := query.get("code", [None])[0]):
                grant["code"] = code
                status, text = 200, "Calendar authorization received. Return to the terminal."
            elif valid and query.get("error"):
                grant["denied"] = True
                status, text = 400, "Calendar authorization was declined."
            else:
                status, text = 400, "This response does not match the pending calendar authorization."
            body = text.encode()
            self.send_response(status)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_):
            pass

    with HTTPServer(("127.0.0.1", 0), Callback) as server:
        redirect = f"http://127.0.0.1:{server.server_port}/oauth"
        params = {
            "client_id": client_id,
            "redirect_uri": redirect,
            "response_type": "code",
            "scope": SCOPE,
            "access_type": "offline",
            "prompt": "consent",
            "state": state,
            "code_challenge": challenge,
            "code_challenge_method": "S256",
        }
        print("Open this address in your browser and approve read access to Calendar.")
        print(AUTHORIZE_URL + "?" + urlencode(params), flush=True)
        server.timeout = 0.5
        deadline = time.monotonic() + 300
        while not grant and time.monotonic() < deadline:
            server.handle_request()
    if not grant.get("code"):
        raise RuntimeError("Google Calendar authorization was declined or timed out.")
    return grant["code"], redirect


def exchange(client, code, redirect, verifier):
    data = urlencode({
        "client_id": client["client_id"],
        "client_secret": client["client_secret"],
        "code": code,
        "code_verifier": verifier,
        "redirect_uri": redirect,
        "grant_type": "authorization_code",
    }).encode()
    request = Request(TOKEN_URL, data=data, headers={"Content-Type": "application/x-www-form-urlencoded"})
    try:
        with urlopen(request, timeout=20) as response:
            body = json.load(response)
    except HTTPError as error:
        raise RuntimeError(f"Google declined the token exchange (HTTP {error.code}).") from None
    except (URLError, TimeoutError, ValueError):
        raise RuntimeError("The Google token exchange could not be completed.") from None
    token = body.get("refresh_token")
    if not isinstance(token, str) or not token:
        raise RuntimeError("Google did not return a refresh token. Check the desktop OAuth client and consent.")
    if "scope" in body and SCOPE not in body["scope"].split():
        raise RuntimeError("Google did not grant read access to Calendar events.")
    return token


def write_env(path, client, token):
    values = {
        "ADLAMRUB_GOOGLE_CLIENT_ID": client["client_id"],
        "ADLAMRUB_GOOGLE_CLIENT_SECRET": client["client_secret"],
        "ADLAMRUB_GOOGLE_REFRESH_TOKEN": token,
    }
    if any(not isinstance(value, str) or not value or any(ch in value for ch in "'\\\r\n\x00")
           for value in values.values()):
        raise RuntimeError("Google returned credentials in an unsupported format.")
    handle = tempfile.NamedTemporaryFile(mode="w", dir=path.parent, prefix=".calendar-", delete=False)
    temporary_path = Path(handle.name)
    try:
        with handle:
            for key, value in values.items():
                handle.write(f"{key}='{value}'\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.link(temporary_path, path)
    finally:
        temporary_path.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("client_secrets", type=Path, help="Google OAuth desktop client JSON")
    parser.add_argument("--output", type=Path, default=Path(".env.calendar"))
    args = parser.parse_args()
    try:
        if args.output.exists():
            raise RuntimeError(f"{args.output} already exists. Choose a separate output path.")
        try:
            client = json.loads(args.client_secrets.read_text(encoding="utf-8"))["installed"]
            if not client["client_id"] or not client["client_secret"]:
                raise ValueError
        except (KeyError, TypeError, ValueError):
            raise RuntimeError("Use the JSON credentials for a Google Desktop OAuth client.") from None
        verifier = secrets.token_urlsafe(48)
        code, redirect = receive_code(client["client_id"], verifier)
        token = exchange(client, code, redirect, verifier)
        write_env(args.output, client, token)
    except (OSError, RuntimeError) as error:
        parser.exit(1, f"{error}\n")
    print(f"Saved Calendar credentials to {args.output}.")


if __name__ == "__main__":
    main()
