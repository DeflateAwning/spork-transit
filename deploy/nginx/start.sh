#!/bin/sh
# Runs nginx on plain HTTP until certbot has a certificate, then adds HTTPS.
# Reloads whenever the certificate changes, i.e. after each renewal.
set -eu

here=$(dirname "$0")
conf=${CONF_DIR:-/etc/nginx/conf.d}
cert=${CERT_FILE:-/etc/letsencrypt/live/spork/fullchain.pem}
export SPORK_RESOLVER="${SPORK_RESOLVER:-127.0.0.11}" SPORK_UPSTREAM="${SPORK_UPSTREAM:-server:8080}"

write() {
    # Name the variables so that nginx's own $variables are left alone.
    envsubst '$SPORK_DOMAIN $SPORK_RESOLVER $SPORK_UPSTREAM' < "$here/$1.conf" > "$conf/$2"
}
fingerprint() {
    # No certificate yet is a normal state, not an error.
    if [ -r "$cert" ]; then cksum < "$cert"; fi
}

write http default.conf
active=$(fingerprint)
if [ -n "$active" ]; then
    write https https.conf
fi

# Event streams never finish by themselves; don't let them hold up a stop.
nginx -g 'daemon off; worker_shutdown_timeout 5s;' &
nginx=$!
trap 'kill -QUIT $nginx; wait $nginx || true; exit 0' TERM INT QUIT

while kill -0 $nginx 2>/dev/null; do
    sleep "${CHECK_SECS:-30}" &
    wait $! || true
    current=$(fingerprint)
    if [ -n "$current" ] && [ "$current" != "$active" ]; then
        write https https.conf
        if nginx -t -q; then
            echo "certificate changed, reloading"
            nginx -s reload
            active=$current
        fi
    fi
done
wait $nginx
