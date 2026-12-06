#!/bin/sh
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
config_dir="$HOME/.config/adlamrub"
config="$config_dir/device-model.env"
if [ ! -f "$config" ]; then
    umask 077
    mkdir -p "$config_dir"
    temporary=$(mktemp "$config_dir/device-model.XXXXXXXX")
    trap 'rm -f "$temporary"' EXIT
    key=$(openssl rand -hex 32)
    printf 'ADLAMRUB_DEVICE_GATEWAY_KEY=sk-%s\n' "$key" > "$temporary"
    ln "$temporary" "$config" 2>/dev/null || test -f "$config"
    rm -f "$temporary"
    trap - EXIT
fi
docker compose --env-file "$config" -f "$root/compose.device-model.yaml" up -d --wait

key=${ADLAMRUB_DEVICE_GATEWAY_KEY:-$(sed -n 's/^ADLAMRUB_DEVICE_GATEWAY_KEY=//p' "$config")}
port=${ADLAMRUB_DEVICE_GATEWAY_PORT:-4401}
printf '%s\n' 'Loading the local device model…'
printf 'header = "Authorization: Bearer %s"\n' "$key" |
    curl --config - --noproxy '*' --fail --silent --show-error --max-time 150 \
        --header 'Content-Type: application/json' \
        --data '{"model":"adlamrub-device","messages":[{"role":"user","content":"Reply OK."}],"max_tokens":4}' \
        --output /dev/null "http://127.0.0.1:$port/v1/chat/completions"
printf '%s\n' 'The local device model is ready.'
