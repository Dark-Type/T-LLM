#!/bin/sh
set -eu

cd "$(dirname "$0")"

ip=false
if [ "${1:-}" = --ip ]; then
    ip=true
    shift
fi
if [ "$#" -ne 1 ]; then
    printf 'Usage: %s [--ip] HOST\n' "$0" >&2
    exit 2
fi
host=$1
case "$host" in
    *[!A-Za-z0-9.-]*) printf 'Invalid host name.\n' >&2; exit 2 ;;
esac
if ! printf '%s\n' "$host" | grep -Eq '^[A-Za-z0-9][A-Za-z0-9.-]*\.[A-Za-z0-9]+$'; then
    printf 'Expected a DNS name or an IPv4 address.\n' >&2
    exit 2
fi

certbot=/opt/burmalda-certbot/venv/bin/certbot
if [ "$ip" = true ]; then
    set -- --ip-address "$host" --required-profile shortlived
else
    set -- -d "$host"
fi
"$certbot" certonly --webroot -w /var/www/burmalda-acme --cert-name "$host" \
    --keep-until-expiring --non-interactive --agree-tos --register-unsafely-without-email "$@"

site="/etc/nginx/sites-available/burmalda-$host"
link="/etc/nginx/sites-enabled/burmalda-$host"
sed "s/__BURMALDA_NAME__/$host/g" nginx-vps-https.conf > "$site"
if [ ! -e "$link" ]; then
    ln -s "$site" "$link"
    if ! nginx -t; then
        unlink "$link"
        exit 1
    fi
fi
nginx -t && systemctl reload nginx
