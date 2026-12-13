#!/usr/bin/env bash
# Everything on the Okkama side that needs neither the native extension nor a
# server (scripts/okkama-tests.sh has the rest):
#
#  1. okkama fmt --check, okkama check and okkama lint on every source;
#  2. the module's own tests (okkama run -t src/memcached.ok): expiry, item
#     and answer decoding, which need no native code;
#  3. the README's quickstart is examples/quickstart.ok, byte for byte, and
#     its output block is examples/quickstart.expected;
#  4. a clean Blade project with a copy of this repository as pkg/memcached:
#     blade sync, then okkama check of the quickstart and the suites.
#
# Needs okkama and blade (0.7.5) on PATH, rsync and python3.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
cd "$here"
status=0
step() { echo "== $*"; }

step "format"
okkama fmt --check src/*.ok tests/*.ok examples/*.ok || status=1

step "check and lint"
for f in src/*.ok tests/*.ok; do
    okkama check "$f" || status=1
    okkama lint "$f" || status=1
done

step "module tests"
okkama run -t src/memcached.ok || status=1

step "README quickstart is examples/quickstart.ok"
python3 -I - "$here" <<'PY' || status=1
import re, sys, pathlib
root = pathlib.Path(sys.argv[1])
readme = (root / "README.md").read_text(encoding="utf-8")
m = re.search(r"<!-- quickstart:begin -->\n```(?:okkama|typescript)\n(.*?)```\n<!-- quickstart:end -->", readme, re.S)
if not m:
    sys.exit("README.md has no quickstart block between the markers")
if m.group(1) != (root / "examples/quickstart.ok").read_text(encoding="utf-8"):
    sys.exit("README.md quickstart differs from examples/quickstart.ok")
m = re.search(r"<!-- output:begin -->\n```text\n(.*?)```\n<!-- output:end -->", readme, re.S)
if not m or m.group(1) != (root / "examples/quickstart.expected").read_text(encoding="utf-8"):
    sys.exit("README.md quickstart output differs from examples/quickstart.expected")
print("README quickstart and its output match the examples")
PY

step "clean Blade project (sync and compile only)"
OKKAMA_MEMCACHED_CHECK_ONLY=1 scripts/okkama-tests.sh || status=1

[[ $status == 0 ]] && echo "all checks passed" || echo "CHECKS FAILED" >&2
exit $status
