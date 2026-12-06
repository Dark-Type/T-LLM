#!/usr/bin/env python3
"""Rehearse the VPS walkthrough in a disposable local Docker project."""

import argparse
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
COMPOSE_FILES = ("compose.yaml", "tests/compose.fixture.yaml", "compose.observability.yaml")


def run(*command, env=None, cwd=ROOT, timeout=600):
    subprocess.run(command, cwd=cwd, env=env, check=True, timeout=timeout)


def stage_sources(stage):
    for relative in (*COMPOSE_FILES, "Cargo.toml", "Cargo.lock", "Dockerfile", ".dockerignore"):
        path = stage / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / relative, path)
    for relative in ("crates", "deploy", "tests/fixtures"):
        shutil.copytree(ROOT / relative, stage / relative)


def isolated_env():
    prefixes = ("BURMALDA_", "OTEL_", "LITELLM_", "COMPOSE_")
    return {key: value for key, value in os.environ.items()
            if not key.startswith(prefixes) and key not in {"OPENAI_API_KEY", "POSTGRES_PASSWORD"}}


def verify_local(checks, suffix):
    env = isolated_env()
    sandbox_image = "burmalda-sandbox:rehearsal-" + suffix
    run("cargo", "build", "--locked", "-p", "burmalda-agent", "-p", "burmalda-channels", env=env)

    def step(name, *args, step_env=env):
        print(f"\n{name}", flush=True)
        started = time.monotonic()
        run(*args, env=step_env)
        checks[name] = round(time.monotonic() - started, 2)

    step("Telegram to CLI handoff", sys.executable, "tests/channels_smoke.py")
    step("Bluetooth capability discovery and approvals", sys.executable, "tests/local_ble_smoke.py")
    try:
        run("docker", "build", "-f", "deploy/Dockerfile.sandbox", "-t", sandbox_image, ".",
            env=env)
        step("Sandbox file edit and tests", sys.executable, "tests/sandbox_smoke.py",
             step_env={**env, "SANDBOX_TEST_IMAGE": sandbox_image})
    finally:
        subprocess.run(["docker", "image", "rm", sandbox_image], cwd=ROOT, env=env,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30)
    step("Recall after compaction and restart",
         "cargo", "test", "--locked", "-p", "burmalda-agent", "--test", "integration",
         "compaction_and_vector_recall_survive_restart_and_chat_model_switch", "--", "--exact")
    step("Durable reminder with the client closed", sys.executable, "tests/integrations_smoke.py")


def verify_compose(checks, suffix, stage):
    env = isolated_env()
    env.update(
        COMPOSE_PROJECT_NAME="burmalda-rehearsal-" + suffix,
        COMPOSE_FILE=os.pathsep.join(COMPOSE_FILES),
        COMPOSE_PARALLEL_LIMIT="1",
        BURMALDA_DOMAIN="localhost",
        BURMALDA_API_TOKEN=secrets.token_hex(32),
        LITELLM_MASTER_KEY="sk-" + secrets.token_hex(32),
        LITELLM_SALT_KEY="sk-" + secrets.token_hex(32),
        POSTGRES_PASSWORD=secrets.token_hex(24),
        BURMALDA_JAEGER_PORT="0",
        BURMALDA_LITELLM_UI_PORT="0",
    )
    stage_sources(stage)

    def compose(*args, timeout=600):
        run("docker", "compose", "--progress", "quiet", *args, env=env, cwd=stage, timeout=timeout)

    name = "Connected Jaeger trace and LiteLLM accounting"
    print(f"\n{name}", flush=True)
    started = time.monotonic()
    try:
        compose("up", "-d", "--wait", "--wait-timeout", "180", "litellm")
        run("sh", "./deploy/create-gateway-key.sh", env=env, cwd=stage, timeout=45)
        compose("up", "-d", "--build", "--wait", "--wait-timeout", "180", "agent")
        trace = stage / "trace.json"
        run(sys.executable, "deploy/trace-smoke.py", "--report", str(trace), env=env, cwd=stage)
        checks[name] = round(time.monotonic() - started, 2)
        return json.loads(trace.read_text(encoding="utf-8"))
    finally:
        compose("down", "--volumes", timeout=60)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, help="Write the captured trace and rehearsal results to JSON.")
    args = parser.parse_args()
    suffix = secrets.token_hex(4)
    report = (args.report or Path(tempfile.gettempdir()) / f"burmalda-demo-{suffix}.json").resolve()
    try:
        checks = {}
        verify_local(checks, suffix)
        with tempfile.TemporaryDirectory(prefix="burmalda-demo-") as directory:
            evidence = verify_compose(checks, suffix, Path(directory))
        evidence.update(environment="local fixture rehearsal", checks_seconds=checks)
        report.write_text(json.dumps(evidence, indent=2) + "\n", encoding="utf-8")
        print(f"\nAll rehearsal checks passed. Trace and accounting report: {report}")
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
