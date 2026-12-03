#!/usr/bin/env bash
# Stops and removes the test servers.
docker rm -f okkama-memcached-plain okkama-memcached-auth >/dev/null 2>&1 || true
echo "memcached test servers removed"
