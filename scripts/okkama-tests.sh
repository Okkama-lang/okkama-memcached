#!/usr/bin/env bash
# The Okkama side end to end, the way a user's project gets the package:
#
#  1. a clean Blade project (.test/blade/app) that depends on a copy of this
#     repository as git would ship it (.test/blade/memcached), declared as a
#     path dependency with [native] allow, installed into pkg/memcached by
#     `blade sync`;
#  2. `blade build` (the extension through cargo build --release --locked)
#     and `blade run` of the README quickstart, compared with
#     examples/quickstart.expected;
#  3. every tests/*.ok suite with `okkama run -t --ext` on the library Blade
#     built (lifecycle.ok last: it freezes and restarts the server).
#
# Needs okkama and blade 0.7.2 on PATH, Rust, the servers of
# scripts/memcached-up.sh, and the Okkama Rust SDK: until okkama-ext is
# published (Okkama #1238), OKKAMA_SDK_CANDIDATE must name an OUT_DIR of
# scripts/sdk-candidate.sh (the SDK packed like a release, plus the crates of
# native/Cargo.lock). Its config.toml, which replaces crates.io with that
# directory, becomes the generated project's .cargo/config.toml, never part of
# this repository; native/Cargo.toml keeps okkama-ext = "0.1.0" and the build
# stays --locked. OKKAMA_SDK_PUBLISHED=1 says the SDK is on crates.io and
# Cargo needs no help. With neither the script stops after step 1 with
# BLOCKED (exit 3).
#
#     . scripts/test-env.sh && scripts/memcached-up.sh
#     scripts/sdk-candidate.sh /path/to/okkama "$PWD/.test/sdk" NAME-VERSION.crate=SHA256...
#     OKKAMA_SDK_CANDIDATE="$PWD/.test/sdk" scripts/okkama-tests.sh
#
# OKKAMA_MEMCACHED_CHECK_ONLY=1 stops after step 1 and type-checks the
# quickstart and the suites against pkg/memcached (no Cargo, no SDK, no
# server). OKKAMA_EXT_CHECK=1 is passed on to okkama (checked ABI views).
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
. "$here/scripts/test-env.sh"
work="${OKKAMA_MEMCACHED_TEST_DIR:-$here/.test/blade}"
rm -rf "$work"
mkdir -p "$work/memcached" "$work/app/src" "$work/app/tests"

# The package exactly as git would ship it (tracked plus new, unignored files).
(cd "$here" && git ls-files -co --exclude-standard | grep -v '^\.test/' | rsync -a --files-from=- ./ "$work/memcached/")

cd "$work/app"
cat > blade.toml <<TOML
[module]
name = "app"
version = "1.0.0"

[build]
entry = "src/main.ok"
output = "target/app.spb"

[dependencies]
memcached = { path = "../memcached", version = "0.1.0" }

[native]
allow = ["memcached"]
TOML
cp "$here/examples/quickstart.ok" src/main.ok
for suite in "$here"/tests/*.ok; do
    # The suites import the package as its own root does; here it is pkg/.
    sed 's|import "src/memcached"|import "pkg/memcached/src/memcached"|' "$suite" > "tests/$(basename "$suite")"
done

echo "== blade sync"
blade sync
for f in src/main.ok tests/*.ok; do
    echo "== okkama check $f"
    okkama check "$f"
done
okkama lint src/main.ok
if [[ "${OKKAMA_MEMCACHED_CHECK_ONLY:-}" == 1 ]]; then
    echo "compiled against pkg/memcached (native build not attempted)"
    exit 0
fi
if [[ -n "${OKKAMA_SDK_CANDIDATE:-}" ]]; then
    mkdir -p .cargo
    cp "$OKKAMA_SDK_CANDIDATE/config.toml" .cargo/config.toml
    echo "== SDK candidate packed locally: $OKKAMA_SDK_CANDIDATE"
elif [[ "${OKKAMA_SDK_PUBLISHED:-0}" != "1" ]]; then
    echo "BLOCKED: the Okkama Rust SDK (okkama-ext 0.1.0) is not published (Okkama-lang/okkama#1238)," >&2
    echo "BLOCKED: so the native extension cannot be built here. Pack a candidate with" >&2
    echo "BLOCKED: scripts/sdk-candidate.sh and set OKKAMA_SDK_CANDIDATE to its output." >&2
    exit 3
fi

echo "== blade build"
blade build
lib="$(ls "$PWD"/target/native/memcached/extension.* | head -1)"
echo "== blade run (README quickstart)"
blade run > "$work/quickstart.out"
diff -u "$here/examples/quickstart.expected" "$work/quickstart.out"
echo "quickstart output matches examples/quickstart.expected"
echo "== blade run --no-native refuses cleanly"
if blade run --no-native > /dev/null 2>&1; then
    echo "expected a refusal without the native library" >&2
    exit 1
fi

status=0
for suite in commands lifecycle; do
    echo "== okkama run -t --ext ... tests/$suite.ok"
    okkama run -t --ext "$lib" "tests/$suite.ok" || status=1
done
[[ $status == 0 ]] && echo "Okkama suites passed" || echo "OKKAMA SUITES FAILED" >&2
exit $status
