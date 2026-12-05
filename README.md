# okkama-memcached

[![CI](https://github.com/Okkama-lang/okkama-memcached/actions/workflows/ci.yml/badge.svg?branch=work/memcached-package)](https://github.com/Okkama-lang/okkama-memcached/actions/workflows/ci.yml)

memcached client for [Okkama](https://github.com/Okkama-lang/okkama): a Blade package (`memcached`)
with a native extension (C ABI 1, Rust SDK `okkama-ext`) over the meta-protocol layer of the
[`memcache`](https://github.com/aisk/rust-memcache) crate.

Status: 0.1.0, work in progress on branch `work/memcached-package`. Not released, not tagged, not
published to any registry.

License: MIT OR Apache-2.0, at your option; see [License](#license).

## Requirements and compatibility

| Component | Version | Notes |
|---|---|---|
| Okkama / Blade | 0.7.2 (released archives, sha256 checked) | `blade build/run` with `[native]`, `okkama run --ext` |
| Okkama Rust SDK | `okkama-ext` 0.1.0, ABI 1, with the cancellation flag of Okkama #1257 | **not published yet**, see [Install](#install) |
| Rust | 1.97 or later (edition 2024) | builds the extension through Blade |
| `memcache` crate | 0.21.0 (pinned, MIT), default features off | only `memcache::exp`: `MetaConnection`, `build_*`, `parse_meta_result` |
| memcached | 1.6.41 (tested, image pinned by digest) | the meta protocol needs memcached 1.6 or later |

| Platform | Okkama side (check, module tests, Blade sync) | Rust core (unit + live tests) | Extension, `blade build/run`, Okkama suites |
|---|---|---|---|
| macOS arm64 | verified locally | verified locally | verified locally |
| Linux x86_64 | CI | CI | **blocked in CI** by the unpublished SDK (see [CI](#ci)); verified locally under emulation (see [Platforms](#platforms)) |

## Install

A project depends on the package by path or git like any Blade package and opts into its native
code:

```toml
[dependencies]
memcached = { path = "../okkama-memcached", version = "0.1.0" }

[native]
allow = ["memcached"]
```

`blade sync` installs it into `pkg/memcached`; `blade build` compiles the extension with
`cargo build --release --locked` (a Rust toolchain is required) and `blade run` loads it.

**Until the SDK is published.** `native/Cargo.toml` asks for `okkama-ext = "0.1.0"` as it will be on
crates.io. Point Cargo at an SDK copy in your project's `.cargo/config.toml` (outside this
repository; nothing here refers to a local path):

```toml
[patch.crates-io]
okkama-ext = { path = "/path/to/okkama/okkama-rs/crates/okkama-ext" }
```

The SDK must have the `cancel: &Cancel` parameter of `#[native(blocking)]` (Okkama #1257). It is
MIT OR Apache-2.0 from Okkama `31325422a` (#1238, Okkama PR #1342) on: use that revision or later.
To build from the `.crate` files a release would publish instead of a checkout, run
`python3 tools/sdk/check.py OUT --commit 31325422a` in the Okkama checkout, check the sha256 of
`OUT/pkg/crates/*.crate` (`okkama-ext-abi-0.1.0.crate`
`c533945a0625fbe190828c546fcd93926c19a720cbaece9ae8633aafdd38da04`, `okkama-ext-macros-0.1.0.crate`
`b1371e19eeb31fb8c5aaf4041851a30177547e755dd6796b9afdad059e141f2b`, `okkama-ext-0.1.0.crate`
`033bca715b17d61834896c485557afe2df77c81c0700fd43a541d7c9f2c2c4ff`), unpack the three and patch all
three crates, not only `okkama-ext`.
`native/Cargo.lock` records the SDK as such a patched path today; once the SDK resolves from
crates.io the lock must be refreshed once.

From a clean checkout of this repository, the whole path (a fresh project with a copy of the
package as `pkg/memcached`, `blade sync`, `blade build`, `blade run` of the quickstart, every
Okkama suite) is one script, see [Tests](#tests).

## Quickstart

This is `examples/quickstart.ok`, run by `scripts/okkama-tests.sh` through `blade run` in a clean
project and compared with `examples/quickstart.expected`; `scripts/check.sh` keeps this README
identical to both. It expects `MEMCACHED_PORT` (and `MEMCACHED_HOST` if not 127.0.0.1).

<!-- quickstart:begin -->
```okkama
module quickstart;

import "pkg/memcached/src/memcached" take Client, Expiry, CasOutcome, MemcachedError;
import "os/environment" take Environment;
import "time/duration" take Duration;
import "io/stdout" take Stdout;

// Stores, reads, counts and swaps a few items. The server comes from the
// environment: MEMCACHED_HOST (127.0.0.1 unless set) and MEMCACHED_PORT.

async main() is int {
    let out = Stdout();
    let env = Environment();
    let client = Client(
        host: env.maybe("MEMCACHED_HOST").text() else "127.0.0.1",
        port: env.int("MEMCACHED_PORT"),
        command_timeout: Duration(seconds: 2.rat())
    );
    out.writeln("connected: ", (await client.connect()).starts_with("1."));

    // A value with flags and an expiry; a miss is none, not an error.
    await client.set(
        key: "quickstart:greeting",
        value: "hello",
        expiry: Expiry.after(Duration(seconds: 60.rat())),
        flags: 1
    );
    match await client.get("quickstart:greeting") {
        case Maybe.some(item): out.writeln(
            "get: ",
            item.string(),
            " (flags ",
            item.flags().string(),
            ")"
        );
        case Maybe.none: out.writeln("get: miss");
    }
    out.writeln("missing: ", (await client.get("quickstart:nothing")) == Maybe.none);

    // add stores only what is not there yet.
    await client.delete("quickstart:lock");
    out.writeln("first add: ", await client.add("quickstart:lock", "mine"));
    out.writeln("second add: ", await client.add("quickstart:lock", "yours"));

    // Counters.
    await client.set("quickstart:visits", "0");
    await client.increment("quickstart:visits");
    out.writeln("visits: ", ((await client.increment("quickstart:visits", 10)) else 0).string());

    // Check-and-set: store only if nobody changed the item since it was read.
    let read = await client.get("quickstart:greeting") else throw MemcachedError.closed;
    let first = await client.check_and_set(item: read, value: "hello again");
    let second = await client.check_and_set(item: read, value: "stale write");
    out.writeln("cas: ", first == CasOutcome.stored, " then ", second == CasOutcome.changed);

    // Several keys in one round trip.
    let found = await client.get_many(
        ["quickstart:greeting", "quickstart:visits", "quickstart:nothing"]
    );
    out.writeln(
        "get_many: ",
        found.size().string(),
        " hits, greeting = ",
        found["quickstart:greeting"].string()
    );

    // Typed errors.
    let refused = try {
        await client.increment("quickstart:greeting");
        "counted";
    }
    catch e is MemcachedError {
        e.text();
    };
    out.writeln("error: ", refused);

    for ["quickstart:greeting", "quickstart:lock", "quickstart:visits"] -> key {
        await client.delete(key);
    }
    client.close();
    0;
}
```
<!-- quickstart:end -->

Output:

<!-- output:begin -->
```text
connected: true
get: hello (flags 1)
missing: true
first add: true
second add: false
visits: 11
cas: true then true
get_many: 2 hits, greeting = hello again
error: MemcachedError.not_numeric
```
<!-- output:end -->

## API

`import "pkg/memcached/src/memcached" take Client, Item, Expiry, CasOutcome, MemcachedError;`

Calls with defaulted parameters are either fully positional or fully named
(`client.set(key: k, value: v, expiry: e, flags: f)`); Okkama does not mix the two.

### Types

| Type | What it is |
|---|---|
| `Client` | One memcached server, one connection, opened on the first command. Settings, all named and optional: `host` (`"localhost"`), `port` (11211), `username` and `password` (both or neither; empty = none), `connect_timeout` (5 s), `command_timeout` (5 s), `value_limit` (1 MiB). A resource: closed by `close()` (idempotent) or when its scope ends. |
| `Item` | What a read found: `key()`, `bytes()`, `string()` (UTF-8, else `not_utf8`), `flags()` (32-bit client flags), `cas()` (the CAS version). |
| `Expiry` | `Expiry.never`, `Expiry.after(Duration)` (whole seconds, 1 s to 30 days), `Expiry.at(Instant)` (a Unix time, rounded up to the second). |
| `CasOutcome` | The answer of `check_and_set`: `stored`, `changed` (EXISTS), `missing` (NOT_FOUND). |
| `MemcachedError` | Every failure; see [Errors](#errors). |

### Client actions

| Action | memcached (meta protocol) | Answer |
|---|---|---|
| `connect()` | TCP, authentication, `version` | the server's version; connects now unless connected |
| `get(key)` | `mg key v f c` | `Maybe<Item>`: none on a miss |
| `get_many(keys)` | one `mg` per distinct key, one write, one round trip | `%string:Item`, hits only |
| `get_and_touch(key, expiry)` | `mg key v f c T…` | `Maybe<Item>`, with the expiry reset |
| `set(key, value, expiry, flags)` | `ms key S… F… T…` | `void` |
| `add(…)` / `replace(…)` | `ms … ME` / `ms … MR` | `bool`: false when the key holds an item / holds none |
| `append(key, value)` / `prepend(key, value)` | `ms … MA` / `ms … MP` | `bool`: false when there is no item; flags and expiry are kept |
| `check_and_set(item, value, expiry, flags)` | `ms … C<cas>` | `CasOutcome` |
| `delete(key)` | `md key` | `bool`: false when there was none |
| `touch(key, expiry)` | `mg key T…` | `bool`: false when there is no item |
| `increment(key, by)` / `decrement(key, by)` | `ma key [MD] D… v` | `Maybe<int>`: the new value, none when there is no item |
| `connected()`, `connects()`, `closed()`, `close()` | - | diagnostics and lifetime |

Every value parameter takes `@byte` or `string` (stored as UTF-8). Keys are `string`.

### Errors

Everything the package throws is `MemcachedError` (and the built-in `Cancelled` when the caller
cancels). The case says what is known about the command:

| Case | Command sent? | Connection | Meaning |
|---|---|---|---|
| `invalid_config(message)` | no | - | a `Client` setting out of range |
| `invalid_key(message)` | no | kept | empty key, or longer than 250 bytes as sent |
| `invalid_argument(message)` | no | kept | expiry, flags or counter step out of range |
| `value_too_large(size, limit)` | no | kept | the value is larger than `value_limit` |
| `connect_failed(message)` | no | - | refused, unreachable, unknown host, `connect_timeout` |
| `auth_failed(message)` | no | - | wrong username or password, or the server wants credentials |
| `closed` | no | - | the client is closed |
| `timeout` | **unknown** | dropped | no complete reply within `command_timeout` |
| `disconnected(message)` | **unknown** | dropped | the connection broke, or `close()` ran, during the command |
| `item_too_large` | yes, not stored | kept | `SERVER_ERROR object too large for cache`; memcached also removed the key's old item |
| `not_numeric` | yes, nothing changed | kept | increment/decrement of a value that is not a decimal number |
| `server(message)` | yes, failed | kept | any other `SERVER_ERROR` (out of memory, …) |
| `rejected(message)` | yes, not run | dropped | `CLIENT_ERROR` or `ERROR` |
| `unexpected_reply(message)` | **unknown** | dropped | a reply the protocol does not allow |
| `not_utf8(offset)` | - | - | `Item.string()` of a value that is not UTF-8 |
| `failed(code, message)` | - | - | a native failure this version does not know |

Messages never contain the password or a value, and keys are never quoted. Native failures are
`NativeFailure` with domain `memcached/native`; the wrapper translates every one of them.

## Semantics

**One connection per client.** A `Client` holds at most one connection. Commands of one client run
one at a time; concurrent Okkama tasks take turns (tested: eight tasks, 400 increments on one
connection). For parallel commands open several clients. There is no pool and no multi-server
routing (see [Support boundaries](#support-boundaries)).

**Lazy connection.** Nothing connects in the constructor. `connect()` or the first command opens the
connection: DNS and TCP, then authentication when credentials are set, then `version`, all within
`connect_timeout`. A failure there (`connect_failed`, `auth_failed`) means the command was not sent.

**Deadlines.** `connect_timeout` bounds opening a connection. `command_timeout` bounds each command
from its first byte written to its last byte read; `get_many` is one command. A caller's own
`Within`/`Before` around a call is honoured too: it cancels the call (see below), and settles at its
own limit.

**Unknown outcomes and no replay.** After `timeout`, `disconnected`, `unexpected_reply` or a
cancellation the command may or may not have taken effect on the server. The connection is dropped
(its place in the protocol is unknown), the error is thrown, and **the command is never sent again**,
not by the package and not on reconnect. The next command opens a new connection. Retrying a
non-idempotent write (`add`, `append`, `increment`, `check_and_set`, …) after such an error is the
caller's decision.

**A connection the server closed while idle** (restart, idle timeout, a proxy) is detected before
the next command is sent: a non-blocking peek finds the end of stream, and the connection is
replaced first. So a server restart does not turn the next command into an unknown outcome (tested
with a real restart). A peer that vanished without closing (a dead host) is only found by the
command's deadline.

**Cancellation.** Every network call is an ABI-1 async native (`#[native(blocking)]`) that runs on
Okkama's blocking pool and takes the call's cancellation flag (`cancel: &Cancel`, Okkama #1257).
While a command runs, a helper thread watches the flag; when the task is cancelled (`cancel()`, a
`Within`/`Before` limit, the run's end), it shuts the socket down, so the blocked read or write
returns at once, and the helper is joined before the call returns. Tested against a frozen server
(`docker pause`): `cancel()` settles in a few milliseconds, `Within(300 ms)` at ~300 ms with
`command_timeout` 1 s, and other tasks keep running meanwhile (a 20 ms ticker kept ticking). A
cancelled command is an unknown outcome like a timeout: the connection is dropped and nothing is
resent. Waiting for a connection (DNS, TCP connect) is interrupted the same way; the connect itself
finishes in the background within `connect_timeout` and closes what it opened.

**Close and lifetime.** `close()` returns at once: it marks the client closed and shuts its socket
down. A command in flight fails with `disconnected("the client was closed")` (outcome unknown), a
connection being opened is abandoned (`closed`, not sent), and every later command throws `closed`.
The native handle is released deterministically by `close()` or when the `Client`'s scope ends;
commands already running keep their own reference until they return.

**Miss versus empty.** A miss is `Maybe.none`; an empty value is an `Item` with zero bytes (tested).

**Values and flags.** Values are bytes, stored and returned exactly (all 256 byte values, CR LF and
NUL tested). Text values are stored as UTF-8 and read back with `Item.string()`. Client flags are an
unsigned 32-bit number stored with the item and returned by reads; append and prepend keep the
item's flags and expiry.

**Keys** are text, sent as UTF-8. A key with a space or a control character travels base64-encoded
(the meta protocol's `b` flag) and is stored under its exact bytes; the 250-byte limit applies to
the key as sent, so such keys hold at most 186 bytes. Empty keys are refused.

**Expiry.** `Expiry.after(span)` takes whole seconds from 1 second to 30 days; memcached would read
a larger number as a Unix time, so use `Expiry.at(instant)` for later times. `Expiry.at` sends the
Unix time rounded up to the second and is compared with the server's clock: skew between client
and server shifts it, and a moment already past expires the item at once (tested). memcached counts
time in whole seconds, so an item may live up to a second shorter or longer than asked. `touch` and
`get_and_touch` set a new expiry; `Expiry.never` there removes the expiry.

**Sizes.** `value_limit` (1 MiB by default, memcached's `-I` default) refuses larger values before
sending. memcached's own limit covers the key and item header too: a value a little under 1 MiB is
stored, one over it is refused with `item_too_large`, the connection stays in step, and memcached
deletes the item the key held (tested). Raise `value_limit` together with the server's `-I`. Values
read are bounded by the crate's 1 GiB ceiling.

**Counters** are unsigned 64-bit decimals: `increment` wraps past 2^64 - 1, `decrement` stops at 0
(both tested). A missing key answers none; the package never creates counters implicitly.

## Security

- **No TLS.** The package speaks plain TCP. The `memcache` crate's meta layer runs over a plain
  `TcpStream`, and its legacy client's OpenSSL-based TLS comes with the semantics below rejected.
  Use memcached on a trusted network, or put a TLS tunnel (stunnel, a sidecar) in between.
- **Authentication** is memcached's ASCII authentication (`-Y authfile`, marked experimental by
  memcached): the username and password are sent in clear text as the first command of each
  connection. They must not contain spaces, colons or control characters. A server without `-Y`
  would store them as an ordinary item: set credentials only for a server that requires them.
  SASL (binary protocol) is not supported.
- **Redaction.** No error message, `NativeFailure` or debug output contains the password or a value;
  keys are not quoted in errors. The Rust `Config` debug form prints `<redacted>` for the password.
- **Trust.** A native extension is trusted code in the Okkama process (Okkama's security model,
  native extensions). Blade builds it from source with `--locked`.

## Support boundaries

| Feature | Status |
|---|---|
| One memcached server, plain TCP, get/multi-get/gat, set/add/replace/append/prepend, cas, delete, touch, incr/decr | supported, tested |
| ASCII authentication (`-Y`) | supported, tested |
| TLS | **not supported** (see Security) |
| SASL authentication (binary protocol) | not supported |
| Several servers, consistent hashing | **not supported**: one `Client` is one server; shard in your code if you need to |
| Connection pool | not provided: one connection per `Client`, open several clients for parallelism |
| `flush_all`, `stats`, `verbosity`, `shutdown` | not provided |
| Meta-protocol extras (leases, stale/invalidate, opaque tokens, no-reply/quiet mode) | not provided |
| Unix sockets, UDP | not supported |
| memcached older than 1.6 (no meta protocol) | not supported |
| Automatic retries | never, by design |

## Design: why the `memcache` crate's meta layer

The ticket asks for an established Rust client behind the local SDK. Compared (crates.io,
2026-12-04):

| Crate | Verdict |
|---|---|
| **`memcache` 0.21.0** (aisk/rust-memcache, MIT, ~4M downloads) | **chosen**, its `exp` meta layer only |
| `memcache` legacy `Client` (same crate) | rejected: `add`/`replace` cannot report NOT_STORED (the reply is folded into `Ok(())`), `cas` folds EXISTS and NOT_FOUND into one `false`, and its r2d2 pool hides the socket, so cancellation could not interrupt a command |
| `memcache::exp::Memcache` / `MetaClient` (same crate, high level) | rejected: hides CAS behind an internal retry loop, refuses empty values (folds them into misses), pools sockets out of reach |
| `async-memcached` (Shopify), `memcache-async` | rejected: async, would need their own runtime inside the extension (Okkama's reactor is not shared with it) for the same blocking-pool scheduling |
| `bmemcached`, `memcached-rs`, `rsmc-core` | rejected: unmaintained (2018-2021) or binary protocol only |

The meta layer gives a single blocking `MetaConnection` over a `TcpStream` the package opens itself,
typed command builders (`build_get/set/delete/arithmetic`) and reply parsing (`parse_meta_result`):
explicit return codes (HD, NS, EX, NF, EN), CAS, client flags, binary-safe keys (base64) and values,
and a 1 GiB bound on announced values. The package keeps the socket's twin to shut it down on
cancellation or `close`, and adds what the crate lacks: authentication and `version` on the raw
socket before the meta layer takes it, the stale-connection check, and the lifecycle rules above
(`core/src/session.rs`). The crate's `exp` API is marked experimental, so the version is pinned
exactly. Weight: default features off (no OpenSSL, no tokio); the crate still brings `r2d2`, `rand`
and `url` (with ICU's IDNA tables) for its other clients: 72 crates in `native/Cargo.lock`, a 750 KB
extension on macOS arm64.

A command costs one short-lived helper thread (about 20 µs) that watches the cancellation flag; the
package has not been benchmarked beyond that.

## Layout

| Path | Contents |
|---|---|
| `src/memcached.ok` | the public Okkama module, with its module tests |
| `src/native.ok` | native declarations (`memcached/native`) |
| `native/` | the cdylib: SDK glue only |
| `core/` | Rust session logic over the `memcache` crate, with unit tests (scripted servers) and live tests; no SDK |
| `tests/*.ok` | Okkama suites: `commands.ok`, `lifecycle.ok` |
| `examples/quickstart.ok` | the README quickstart and its expected output |
| `scripts/` | test servers, toolchain install, checks, the end-to-end runner |

## Tests

Servers (Docker, `memcached:1.6.41-alpine` pinned by digest): `okkama-memcached-plain` (default
item size limit) and `okkama-memcached-auth` (`-Y` with a test-only password), on 127.0.0.1.
Settings are test-only values in `scripts/test-env.sh`, overridable by environment.

```sh
. scripts/test-env.sh
scripts/memcached-up.sh                   # starts both containers

# Okkama, without native code or a server: fmt, check, lint, module tests,
# README identity, blade sync and compile in a clean project
scripts/check.sh

# Rust core: unit tests (scripted servers), then live tests (one thread:
# they restart and freeze the server)
cargo test --manifest-path core/Cargo.toml --locked --lib
cargo test --manifest-path core/Cargo.toml --locked --test live -- --test-threads 1

# End to end: a clean Blade project with this repository copied as
# pkg/memcached; blade sync, blade build, blade run (quickstart, output
# compared), then tests/commands.ok and tests/lifecycle.ok through the
# extension. okkama and blade 0.7.2 on PATH.
OKKAMA_EXT_SDK=/path/to/okkama/okkama-rs/crates/okkama-ext scripts/okkama-tests.sh

scripts/memcached-down.sh                 # stop them when done
```

`scripts/install-okkama.sh 0.7.2 macos-aarch64 PREFIX` installs a released toolchain after checking
its `.sha256` against the release and against the checksum pinned in the script.

What the suites cover, in Rust and again from Okkama through the extension: every command and its
conditions; miss versus empty; binary values and flags up to 2^32 - 1; keys with spaces, control
characters and non-ASCII text; multi-get with misses and duplicates; CAS stored, changed and
missing; counters wrapping, stopping at zero and refusing text; relative, absolute, past and
touched expiry; values just under and over the item size limit and the old item's removal;
refusals before sending (keys, flags, expiry, value size, settings); concurrent tasks on one
client; a frozen server for `command_timeout`, `Within`, `cancel()` and `close()`, with other tasks
running meanwhile; a real server restart; close semantics; authentication with the right, a wrong
and no password; connect failures. The Rust unit tests add scripted servers: no resend after a
timeout, a dead idle connection replaced before sending, replies that keep the connection in step,
a malformed reply dropping it, `close` during a handshake.

## CI

[`.github/workflows/ci.yml`](.github/workflows/ci.yml), on pushes and pull requests, read-only
token, no secrets ([runs](https://github.com/Okkama-lang/okkama-memcached/actions/workflows/ci.yml)):

- **okkama** (Ubuntu 24.04, x86_64): installs released Okkama 0.7.2 (checksum verified) and runs
  `scripts/check.sh`.
- **core** (Ubuntu 24.04, x86_64): `rustfmt --check` (core and native glue), clippy `-D warnings`,
  `--locked` build, unit tests, live tests against memcached 1.6.41.
- **extension**: builds the native extension, then `blade build`/`blade run` and the Okkama suites
  in a clean project. **Blocked** by Okkama #1238: it needs `okkama-ext`, which is neither published
  nor vendored here, so the job fails with that reason (never green) until the SDK is reachable
  (repository variable `OKKAMA_EXT_SDK` = `git=URL,rev=REV`).

## Platforms

- **macOS arm64**: verified locally end to end with the released 0.7.2 archive: core unit and live
  tests; `scripts/check.sh`; `scripts/okkama-tests.sh` (clean project, `blade sync`, `blade build`,
  `blade run` of the quickstart, both suites), also with `OKKAMA_EXT_CHECK=1`.
- **Linux x86_64**: the Okkama checks and the Rust core with its live tests (cancellation against a
  frozen server included) run in CI on Ubuntu 24.04. The extension has not run natively on Linux:
  the CI job is blocked as described above. Under emulation only: the extension cross-compiled for
  `x86_64-unknown-linux-gnu` (rustc 1.99 in an arm64 container), then the released Linux 0.7.2
  `okkama` in an emulated amd64 container ran the module tests, the quickstart (output identical),
  `tests/commands.ok` with `OKKAMA_EXT_CHECK=1`, and the `lifecycle.ok` cases that need no control
  of the server (shared client, close, authentication, connect failures) against the same
  memcached containers. The frozen-server and restart cases need Docker from inside the test and
  ran on macOS only.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this package by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.

The native library is built from `native/` and `core/` together with the Rust crates pinned in
`native/Cargo.lock` and the Okkama Rust SDK. Those keep their own licenses, and whoever
distributes a built library has to follow them too. The SDK crates (`okkama-ext`,
`okkama-ext-abi`, `okkama-ext-macros`) are MIT OR Apache-2.0 from Okkama `31325422a` (#1238) on;
SDK revisions before it, such as d79ec7cc4, are GPL-3.0-only, and a distributed library built
with one of those may have to meet GPL-3.0 terms.
