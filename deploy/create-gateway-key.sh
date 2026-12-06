#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

usage() {
    printf 'Usage: %s [BUDGET_USD_PER_30_DAYS | --openai BUDGET_USD_PER_30_DAYS | --vps BUDGET_USD_PER_30_DAYS | --vision [BUDGET_USD_PER_30_DAYS] | --voice]\n' "$0" >&2
    exit 2
}

destination=.env.gateway
key_alias=burmalda-agent
key_mode=text
case "${1:-}" in
    --openai)
        [ "$#" -eq 2 ] || usage
        shift
        destination=.env.gateway.openai
        key_alias=burmalda-agent-openai
        ;;
    --vps)
        [ "$#" -eq 2 ] || usage
        shift
        destination=.env.gateway.vps
        key_alias=burmalda-agent-vps
        key_mode=vps
        ;;
    --vision)
        shift
        destination=.env.gateway.vision
        key_alias=burmalda-agent-vision
        key_mode=vision
        ;;
    --voice)
        [ "$#" -eq 1 ] || usage
        shift
        destination=.env.gateway.voice
        key_alias=burmalda-agent-voice
        key_mode=voice
        ;;
esac
[ "$#" -le 1 ] || usage

key_input=/dev/null
if [ -s "$destination" ]; then key_input=$destination; fi

umask 077
key_file=$(mktemp .env.gateway.XXXXXX)
trap 'rm -f "$key_file"' EXIT

key_program=$(cat <<'PY'
import json
import math
import os
import re
import sys
import urllib.error
import urllib.request

models = ["burmalda-chat", "burmalda-embedding"]
if sys.argv[2] == "vision":
    models.append("burmalda-vision")
if sys.argv[2] == "voice":
    models.append("burmalda-transcribe")
existing = sys.stdin.read().strip()
if existing:
    match = re.fullmatch(r"BURMALDA_GATEWAY_KEY=(sk-[A-Za-z0-9_-]+)", existing)
    if not match:
        sys.exit("The existing gateway key file has an unexpected format.")
    endpoint = "/key/update"
    body = {"key": match[1], "models": models}
else:
    endpoint = "/key/generate"
    body = {"key_alias": sys.argv[1], "key_type": "llm_api", "models": models}

if (not existing or sys.argv[2] == "vps") and len(sys.argv) == 4:
    try:
        budget = float(sys.argv[3])
    except ValueError:
        sys.exit("Enter a positive USD budget.")
    if not math.isfinite(budget) or budget <= 0:
        sys.exit("Enter a positive USD budget.")
    body.update(max_budget=budget, budget_duration="30d")
if sys.argv[2] == "vps":
    body.update(rpm_limit=20, tpm_limit=35000, max_parallel_requests=2)

request = urllib.request.Request(
    "http://127.0.0.1:4000" + endpoint,
    data=json.dumps(body).encode(),
    headers={
        "Authorization": "Bearer " + os.environ["LITELLM_MASTER_KEY"],
        "Content-Type": "application/json",
    },
)
try:
    with urllib.request.urlopen(request, timeout=20) as response:
        key = json.load(response).get("key")
except urllib.error.HTTPError as exc:
    sys.exit(f"LiteLLM rejected the virtual key request (HTTP {exc.code}). Check the gateway logs.")
except (ValueError, urllib.error.URLError):
    sys.exit("LiteLLM could not return a virtual key. Check the gateway logs.")
if not existing:
    if not isinstance(key, str) or not re.fullmatch(r"sk-[A-Za-z0-9_-]+", key):
        sys.exit("LiteLLM did not return a usable virtual key.")
    print("BURMALDA_GATEWAY_KEY=" + key)
PY
)

if [ "$key_mode" = vps ]; then
    docker compose -f compose.yaml -f compose.vps.yaml exec -T litellm \
        python -c "$key_program" "$key_alias" "$key_mode" "$@" < "$key_input" > "$key_file"
else
    docker compose exec -T litellm python -c "$key_program" "$key_alias" "$key_mode" "$@" < "$key_input" > "$key_file"
fi

if [ "$key_input" = "$destination" ]; then
    printf 'Updated model access for the existing LiteLLM key in %s.\n' "$destination"
    exit 0
fi

ln "$key_file" "$destination"
printf 'Created the LiteLLM inference key in %s.\n' "$destination"
