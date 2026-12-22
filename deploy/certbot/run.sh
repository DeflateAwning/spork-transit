#!/bin/sh
# Gets a certificate from Let's Encrypt and keeps it renewed.
set -u
trap 'exit 0' TERM INT

while :; do
    # Does nothing unless the certificate is missing, near expiry, or for a
    # different domain.
    if certbot certonly --non-interactive --agree-tos --register-unsafely-without-email \
        --webroot --webroot-path /var/www/acme \
        --cert-name spork --domain "$SPORK_DOMAIN" \
        --keep-until-expiring --renew-with-new-domains; then
        delay=43200
    else
        # Slow enough to stay inside Let's Encrypt's limits on failures.
        echo "no certificate for $SPORK_DOMAIN yet; trying again in an hour"
        delay=3600
    fi
    sleep $delay &
    wait $!
done
