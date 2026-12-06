#!/usr/bin/env python3
"""Check the complete native clock tool round trip on a running Compose stack."""

import argparse
import json
import subprocess
import time
import uuid


def compose(*args, check=True, timeout=20):
    return subprocess.run(
        ["docker", "compose", *args],
        check=check, capture_output=True, text=True, timeout=timeout,
    )


def api(path, body=None):
    args = []
    if body is not None:
        args = [
            "--header", "Content-Type: application/json",
            "--header", f"Idempotency-Key: {uuid.uuid4()}",
            "--data", json.dumps(body),
        ]
    result = compose(
        "exec", "-T", "agent", "sh", "-c",
        'exec curl --fail-with-body --silent --show-error --max-time 10 '
        '-H "Authorization: Bearer $ADLAMRUB_API_TOKEN" "$@"',
        "smoke-clock", *args, "http://127.0.0.1:8080/v1" + path,
        check=False,
    )
    if result.returncode:
        raise RuntimeError(f"API request failed for {path}: {result.stderr.strip()}")
    return json.loads(result.stdout)


def agent_events(run_id):
    logs = compose("logs", "--no-color", "--no-log-prefix", "--since", "30m", "agent")
    for line in logs.stdout.splitlines():
        try:
            fields = json.loads(line).get("fields", {})
        except (ValueError, AttributeError):
            continue
        if fields.get("invocation.run_id") == run_id:
            yield fields


def clock_turn(timeout):
    chat_model = compose("exec", "-T", "agent", "printenv", "ADLAMRUB_MODEL").stdout.strip()
    session = api("/sessions", {"title": "Clock smoke test"})
    start = time.monotonic()
    run = api(f"/sessions/{session['id']}/runs", {
        "channel": "api",
        "input": "Call the clock_utc tool once, then report the UTC timestamp it returns.",
    })
    run_id = run["id"]
    while run["status"] in {"queued", "running", "cancelling"}:
        if time.monotonic() - start >= timeout:
            api(f"/runs/{run_id}/cancel", {})
            raise RuntimeError(f"Timed out waiting for run {run_id}. Cancellation requested.")
        time.sleep(0.25)
        run = api(f"/runs/{run_id}")
    elapsed = time.monotonic() - start
    if run["status"] != "succeeded" or not run["output"]:
        raise RuntimeError(f"Run {run_id} ended in {run['status']}: {run['error']}")
    events = list(agent_events(run_id))
    clock_calls = [
        entry for entry in events
        if entry.get("message") == "tool call completed"
        and entry.get("tool") == "clock_utc" and entry.get("status") == "ok"
    ]
    if len(clock_calls) != 1:
        raise RuntimeError(f"Run {run_id} did not execute exactly one successful clock_utc call.")
    gateway_ms = [
        entry["elapsed_ms"] for entry in events
        if entry.get("message") == "gateway request completed" and entry.get("model") == chat_model
    ]
    if len(gateway_ms) != 2:
        raise RuntimeError(f"Run {run_id} did not complete both model turns.")
    return {
        "run_id": run_id,
        "wall_seconds": round(elapsed, 2),
        "gateway_ms": gateway_ms,
        "clock_tool_calls": len(clock_calls),
        "answer": run["output"],
    }


def memory_peaks():
    running = set(compose("ps", "--status", "running", "--services").stdout.splitlines())
    peaks = {}
    for service in ("caddy", "agent", "litellm", "postgres", "ollama"):
        if service in running:
            result = compose(
                "exec", "-T", service, "sh", "-c",
                "cat /sys/fs/cgroup/memory.peak 2>/dev/null || "
                "cat /sys/fs/cgroup/memory/memory.max_usage_in_bytes 2>/dev/null",
                check=False,
            )
            value = result.stdout.strip()
            peaks[service] = round(int(value) / 1024**2, 1) if value.isdecimal() else None
    return peaks


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", type=int, default=1, help="Number of fresh sessions to test.")
    parser.add_argument("--timeout", type=float, default=420, help="Seconds to wait per run.")
    args = parser.parse_args()
    if args.runs < 1 or not 1 <= args.timeout <= 1200:
        parser.error("Supply at least one run and a timeout between 1 and 1200 seconds.")

    try:
        for _ in range(args.runs):
            print(json.dumps(clock_turn(args.timeout)), flush=True)
        print(json.dumps({"container_peak_mib": memory_peaks()}))
    except (RuntimeError, subprocess.SubprocessError, OSError, ValueError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
