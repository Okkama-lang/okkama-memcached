#!/usr/bin/env bash
# Starts the test servers in Docker (idempotent): okkama-memcached-plain on
# MEMCACHED_PORT and okkama-memcached-auth (ASCII authentication with a
# test-only password) on MEMCACHED_AUTH_PORT, both from the pinned image in
# scripts/test-env.sh, published on 127.0.0.1 only.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
. "$here/scripts/test-env.sh"

start() {
    local name="$1" port="$2"
    shift 2
    if [[ "$(docker inspect -f '{{.State.Running}}' "$name" 2>/dev/null || true)" == true ]]; then
        return
    fi
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker run -d --name "$name" -p "127.0.0.1:$port:11211" "$@" >/dev/null
}

start okkama-memcached-plain "$MEMCACHED_PORT" "$MEMCACHED_IMAGE" memcached -m 64

# The auth file is copied into the container, not mounted: nothing of it stays
# on the host.
docker rm -f okkama-memcached-auth >/dev/null 2>&1 || true
docker create --name okkama-memcached-auth -p "127.0.0.1:$MEMCACHED_AUTH_PORT:11211" \
    "$MEMCACHED_IMAGE" memcached -m 16 -Y /tmp/auth >/dev/null
authfile="$(mktemp)"
trap 'rm -f "$authfile"' EXIT
printf '%s:%s\n' "$MEMCACHED_USER" "$MEMCACHED_PASSWORD" > "$authfile"
chmod 644 "$authfile"
docker cp "$authfile" okkama-memcached-auth:/tmp/auth >/dev/null
docker start okkama-memcached-auth >/dev/null

for port in "$MEMCACHED_PORT" "$MEMCACHED_AUTH_PORT"; do
    for _ in $(seq 1 50); do
        if (exec 3<>"/dev/tcp/$MEMCACHED_HOST/$port") 2>/dev/null; then
            break
        fi
        sleep 0.2
    done
done
echo "memcached: plain on $MEMCACHED_HOST:$MEMCACHED_PORT, auth on $MEMCACHED_HOST:$MEMCACHED_AUTH_PORT"
