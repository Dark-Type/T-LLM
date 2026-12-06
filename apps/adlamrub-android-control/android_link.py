"""Relay the native companion pipe over an owner-configured, loopback ADB forward."""

import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import re
import socket
import subprocess
import sys

LIMIT = 8192


def pairing_token(path):
    token = Path(path).read_text(encoding="utf-8").strip()
    if not re.fullmatch(r"[0-9a-f]{64}", token):
        raise ValueError("Use the 64-character pairing token shown by the course app.")
    return token


@contextmanager
def forward(adb, serial, token):
    command = [adb, "-s", serial]
    endpoint = f"localabstract:adlamrub.course.{token[:16]}"
    result = subprocess.run(command + ["forward", "tcp:0", endpoint],
                            check=True, capture_output=True, text=True, timeout=10)
    port = int(result.stdout.strip())
    try:
        yield port
    finally:
        subprocess.run(command + ["forward", "--remove", f"tcp:{port}"],
                       check=False, capture_output=True, timeout=10)


def line(stream):
    data = stream.readline(LIMIT + 1)
    if not data:
        return None
    if len(data) > LIMIT or not data.endswith(b"\n"):
        raise ValueError("Invalid course companion frame.")
    return data


def relay(port, token):
    with socket.create_connection(("127.0.0.1", port), timeout=2) as bridge, bridge.makefile("rb") as inbound:
        bridge.sendall(json.dumps({"op": "pair", "token": token}).encode() + b"\n")
        accepted = line(inbound)
        if accepted is None or json.loads(accepted) != {"value": None}:
            raise ValueError("The course device did not accept pairing.")
        while (request := line(sys.stdin.buffer)) is not None:
            bridge.sendall(request)
            response = line(inbound)
            if response is None:
                raise ValueError("The course device disconnected.")
            sys.stdout.buffer.write(response)
            sys.stdout.buffer.flush()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--pairing-file", type=Path, required=True)
    args = parser.parse_args()
    if not 1 <= args.port <= 65535:
        parser.error("Use the assigned loopback ADB port.")
    try:
        relay(args.port, pairing_token(args.pairing_file))
    except (OSError, ValueError):
        raise SystemExit("The local Android link closed or could not pair.") from None


if __name__ == "__main__":
    main()
