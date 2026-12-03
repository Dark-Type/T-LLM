#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

if [ "$#" -ne 1 ]; then
    printf 'Usage: %s BUDGET_USD_PER_30_DAYS\n' "$0" >&2
    exit 2
fi

if [ -s .env.gateway ]; then
    printf '%s\n' 'Gateway key already configured in .env.gateway.'
    exit 0
fi

umask 077
key_file=$(mktemp .env.gateway.XXXXXX)
trap 'rm -f "$key_file"' EXIT

docker compose exec -T litellm python - "$1" > "$key_file" <<'PY'
import json
import math
import os
import re
import sys
import urllib.error
import urllib.request

try:
    budget = float(sys.argv[1])
except ValueError:
    budget = float("nan")
if not math.isfinite(budget) or budget <= 0:
    sys.exit("Enter a positive USD budget.")

request = urllib.request.Request(
    "http://127.0.0.1:4000/key/generate",
    data=json.dumps({
        "key_alias": "burmalda-agent",
        "key_type": "llm_api",
        "models": ["burmalda-chat"],
        "max_budget": budget,
        "budget_duration": "30d",
    }).encode(),
    headers={
        "Authorization": "Bearer " + os.environ["LITELLM_MASTER_KEY"],
        "Content-Type": "application/json",
    },
)
try:
    with urllib.request.urlopen(request, timeout=20) as response:
        key = json.load(response).get("key")
except urllib.error.HTTPError as exc:
    sys.exit(f"LiteLLM rejected virtual key creation (HTTP {exc.code}). Check the gateway logs.")
except (ValueError, urllib.error.URLError):
    sys.exit("LiteLLM could not return a virtual key. Check the gateway logs.")
if not isinstance(key, str) or not re.fullmatch(r"sk-[A-Za-z0-9_-]+", key):
    sys.exit("LiteLLM did not return a usable virtual key.")
print("BURMALDA_GATEWAY_KEY=" + key)
PY

ln "$key_file" .env.gateway
printf '%s\n' 'Created the budgeted LiteLLM key in .env.gateway.'
