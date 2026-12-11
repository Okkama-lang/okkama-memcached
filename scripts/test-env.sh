# Test settings, sourced by the scripts and by CI: test-only values, never
# real credentials. Override any of them in the environment.
export MEMCACHED_IMAGE="${MEMCACHED_IMAGE:-memcached:1.6.41-alpine@sha256:65c80b311a9601ef5ca8af3814e5cd06a9c4277ea139d80bd53da6b4d39eb46e}"
export MEMCACHED_HOST="${MEMCACHED_HOST:-127.0.0.1}"
# The plain server: default item size limit (1 MiB), 64 MiB of memory.
export MEMCACHED_PORT="${MEMCACHED_PORT:-21211}"
# The server that requires ASCII authentication (-Y authfile).
export MEMCACHED_AUTH_PORT="${MEMCACHED_AUTH_PORT:-21212}"
export MEMCACHED_USER="${MEMCACHED_USER:-okkama}"
export MEMCACHED_PASSWORD="${MEMCACHED_PASSWORD:-test-only-password}"
# The command that restarts the plain server, for the restart tests.
export MEMCACHED_RESTART="${MEMCACHED_RESTART:-docker restart okkama-memcached-plain}"
# Freeze and thaw the plain server, for the timeout and cancellation tests.
export MEMCACHED_PAUSE="${MEMCACHED_PAUSE:-docker pause okkama-memcached-plain}"
export MEMCACHED_RESUME="${MEMCACHED_RESUME:-docker unpause okkama-memcached-plain}"
