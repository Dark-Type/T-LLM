#!/usr/bin/env python3
"""Verify a complete clock trace and its LiteLLM spend rows on a running Compose stack."""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import time
from urllib.error import URLError
from urllib.request import urlopen
from uuid import UUID

SPEND_QUERY = r"""
from datetime import datetime, timedelta, timezone
import json, os, sys
from urllib.parse import urlencode
from urllib.request import Request, urlopen

now = datetime.now(timezone.utc)
start = (now - timedelta(minutes=20)).strftime("%Y-%m-%d %H:%M:%S")
end = (now + timedelta(minutes=5)).strftime("%Y-%m-%d %H:%M:%S")
headers = {"Authorization": "Bearer " + os.environ["LITELLM_MASTER_KEY"]}
rows = {}
for request_id in sys.argv[1:]:
    query = urlencode({"request_id": request_id, "start_date": start, "end_date": end, "page_size": 5})
    url = "http://127.0.0.1:4000/spend/logs/v2?" + query
    with urlopen(Request(url, headers=headers), timeout=5) as response:
        data = json.load(response)["data"]
    for row in data:
        if row["request_id"] == request_id:
            rows[request_id] = {key: row[key] for key in (
                "request_id", "prompt_tokens", "completion_tokens", "total_tokens", "spend"
            )}
print(json.dumps(rows))
"""


def compose(*args, payload=None):
    result = subprocess.run(["docker", "compose", *args], input=payload,
                            text=True, capture_output=True, timeout=35)
    if result.returncode:
        raise RuntimeError(f"Compose {args[0]} failed: {result.stderr.strip()}")
    return result.stdout


def service_origin(service, port):
    address = compose("port", service, str(port)).strip()
    if not address.startswith("127.0.0.1:"):
        raise RuntimeError(f"{service} needs a loopback port from compose.observability.yaml.")
    return "http://" + address


def attrs(span):
    return {tag["key"]: tag["value"] for tag in span.get("tags", [])}


def parent(span):
    return next((ref["spanID"] for ref in span.get("references", []) if ref["refType"] == "CHILD_OF"), None)


def service(trace, span):
    return trace["processes"][span["processID"]]["serviceName"]


def inspect_trace(trace):
    spans = trace["spans"]
    agent = [span for span in spans if service(trace, span) == "adlamrub-agent"]
    roots = [span for span in agent if span["operationName"] == "adlamrub.run"]
    if len(roots) != 1:
        return None
    root = roots[0]
    children = [span for span in agent if parent(span) == root["spanID"]]
    queue = [span for span in children if span["operationName"] == "adlamrub.run.queue"]
    tools = [span for span in children if span["operationName"] == "adlamrub.tool.execute"]
    calls = [span for span in children if span["operationName"] == "adlamrub.model.call"]
    proxy = [span for span in spans if service(trace, span) == "adlamrub-litellm"]
    gateway_parents = {parent(span) for span in proxy}
    if len(queue) != 1 or len(tools) != 1 or len(calls) != 2:
        return None
    if any(span["spanID"] not in gateway_parents for span in calls):
        return None
    assert attrs(root)["adlamrub.run.status"] == "succeeded"
    assert attrs(tools[0])["gen_ai.tool.name"] == "clock_utc"
    assert attrs(tools[0])["adlamrub.tool.outcome"] == "ok"
    assert all(attrs(span)["gen_ai.usage.input_tokens"] > 0 for span in calls)
    assert all(attrs(span)["gen_ai.usage.output_tokens"] > 0 for span in calls)
    return root, sorted(calls, key=lambda span: span["startTime"])


def wait_for_trace(url, timeout):
    end = time.monotonic() + timeout
    last = []
    while time.monotonic() < end:
        try:
            with urlopen(url, timeout=5) as response:
                traces = json.load(response)["data"] or []
            if traces:
                trace = traces[0]
                last = sorted((service(trace, span), span["operationName"]) for span in trace["spans"])
                if result := inspect_trace(trace):
                    return trace, result
        except (URLError, TimeoutError, ConnectionError):
            pass
        time.sleep(0.5)
    raise RuntimeError(f"The connected run trace did not reach Jaeger. Observed spans: {last}")


def wait_for_spend(calls, timeout):
    candidates = [
        tuple(dict.fromkeys(value for value in (attrs(span).get("gen_ai.response.id"), attrs(span).get("litellm.call.id")) if value))
        for span in calls
    ]
    if not all(candidates):
        raise RuntimeError("The model spans omitted LiteLLM's response and call IDs.")
    ids = tuple(dict.fromkeys(value for group in candidates for value in group))
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        rows = json.loads(compose("exec", "-T", "litellm", "python", "-", *ids, payload=SPEND_QUERY))
        matched = [next((rows[id] for id in group if id in rows), None) for group in candidates]
        if all(matched):
            if len({row["request_id"] for row in matched}) != len(calls):
                raise RuntimeError("Expected one distinct spend row for each model call.")
            for row, call in zip(matched, calls):
                tags = attrs(call)
                assert row["prompt_tokens"] == tags["gen_ai.usage.input_tokens"], row
                assert row["completion_tokens"] == tags["gen_ai.usage.output_tokens"], row
            return matched
        time.sleep(1)
    raise RuntimeError("LiteLLM did not commit a spend row for each model call.")


def verify(timeout, model_timeout):
    jaeger = service_origin("jaeger", 16686)
    litellm = service_origin("litellm", 4000)
    smoke = subprocess.run(
        [sys.executable, str(Path(__file__).with_name("smoke-clock.py")), "--timeout", str(model_timeout)],
        check=True, capture_output=True, text=True, timeout=model_timeout + 45,
    )
    clock, peaks = [json.loads(line) for line in smoke.stdout.splitlines()]
    trace_id = UUID(clock["run_id"]).hex
    trace, (root, calls) = wait_for_trace(jaeger + "/api/traces/" + trace_id, timeout)
    if "Call the clock_utc tool once" in json.dumps(trace):
        raise RuntimeError("The trace captured the smoke test prompt.")
    rows = wait_for_spend(calls, timeout)
    return {
        "run": clock,
        **peaks,
        "trace_id": trace_id,
        "jaeger_url": jaeger + "/trace/" + trace_id,
        "litellm_ui": litellm + "/ui",
        "litellm_accounting": rows,
        "total_tokens": sum(row["total_tokens"] for row in rows),
        "spend_usd": sum(row["spend"] for row in rows),
        "timeline": [
            {
                "service": service(trace, span), "operation": span["operationName"],
                "span_id": span["spanID"], "parent_span_id": parent(span),
                "start_ms": round((span["startTime"] - root["startTime"]) / 1000, 3),
                "duration_ms": round(span["duration"] / 1000, 3),
                **({"tool": attrs(span)["gen_ai.tool.name"]} if "gen_ai.tool.name" in attrs(span) else {}),
            }
            for span in sorted(trace["spans"], key=lambda span: span["startTime"])
        ],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--timeout", type=int, default=60, help="Seconds to wait for each telemetry sink.")
    parser.add_argument("--model-timeout", type=int, default=180)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    try:
        report = verify(args.timeout, args.model_timeout)
        if args.report:
            args.report.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Connected trace {report['trace_id']}: {len(report['timeline'])} spans, "
              f"{report['total_tokens']} tokens, USD {report['spend_usd']:.6f}.")
        print(f"Jaeger: {report['jaeger_url']}")
        print(f"LiteLLM Admin UI: {report['litellm_ui']}")
    except subprocess.CalledProcessError as error:
        parser.exit(1, (error.stderr or str(error)).strip() + "\n")
    except (AssertionError, RuntimeError, OSError, ValueError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
