//! `memcached/native`: the ABI-1 surface of okkama-memcached.
//!
//! Everything that touches the network is `#[native(blocking)]`: it runs on
//! Okkama's blocking pool, never on the VM thread, and takes the call's
//! cancellation flag (`cancel: &Cancel`, Okkama #1257), which the core watches
//! to interrupt the exchange. The functions only translate arguments into
//! `okkama_memcached_core` calls and core errors into `Failure { code, message }`;
//! the Okkama wrapper (`src/memcached.ok`) turns those into `MemcachedError`.
//!
//! Argument conventions: keys and values are `@byte`; an expiry `ttl` is
//! memcached's exptime, -1 meaning "none given"; an item comes back as
//! `[value, flags, cas]` with flags and cas as ASCII decimals, a miss as `[]`.

use okkama_ext::{BigInt, Cancel, Failure, Shared, extension, native, state};
use okkama_memcached_core::{Config, Error, Item, Mode, Session, Stored};
use std::time::Duration;

/// One client: a session with at most one connection.
#[state(shared)]
pub struct Connection(Session);

fn fail(error: Error) -> Failure {
    Failure::new(error.code(), error.message())
}

fn invalid_config(message: &str) -> Failure {
    Failure::new("invalid_config", message)
}

fn invalid_argument(message: &str) -> Failure {
    Failure::new("invalid_argument", message)
}

fn millis(ms: i64, what: &str) -> Result<Duration, Failure> {
    if ms <= 0 {
        return Err(invalid_config(&format!("{what} must be positive")));
    }
    Ok(Duration::from_millis(ms as u64))
}

fn exptime(ttl: i64) -> Result<Option<u32>, Failure> {
    match ttl {
        -1 => Ok(None),
        ttl => u32::try_from(ttl).map(Some).map_err(|_| invalid_argument("an expiry must be 0 to 2^32 - 1")),
    }
}

fn item(found: Option<Item>) -> Vec<Vec<u8>> {
    match found {
        None => Vec::new(),
        Some(Item { value, flags, cas }) => vec![value, flags.to_string().into_bytes(), cas.to_string().into_bytes()],
    }
}

/// A client of host:port; nothing connects yet. Failures: invalid_config.
#[native]
fn open(
    host: &str,
    port: i64,
    username: Option<String>,
    password: Option<Vec<u8>>,
    connect_ms: i64,
    command_ms: i64,
    value_limit: i64,
) -> Result<Connection, Failure> {
    let port = u16::try_from(port).ok().filter(|p| *p > 0).ok_or_else(|| invalid_config("port must be 1..65535"))?;
    let mut config = Config::new(host, port);
    config.credentials = match (username, password) {
        (None, None) => None,
        (Some(user), Some(password)) => {
            Some((user, String::from_utf8(password).map_err(|_| invalid_config("the password must be UTF-8"))?))
        }
        _ => return Err(invalid_config("username and password go together")),
    };
    config.connect_timeout = millis(connect_ms, "connect_timeout")?;
    config.command_timeout = millis(command_ms, "command_timeout")?;
    config.value_limit = usize::try_from(value_limit).map_err(|_| invalid_config("value_limit must be positive"))?;
    Session::new(config).map(Connection).map_err(fail)
}

/// Connects unless connected; the server's version.
#[native(blocking)]
fn connect(connection: Shared<Connection>, cancel: &Cancel) -> Result<String, Failure> {
    connection.0.connect(&|| cancel.requested()).map_err(fail)
}

/// The item under key, `[value, flags, cas]`, or `[]` on a miss; ttl >= 0
/// also sets its expiry.
#[native(blocking)]
fn get(connection: Shared<Connection>, key: Vec<u8>, ttl: i64, cancel: &Cancel) -> Result<Vec<Vec<u8>>, Failure> {
    let touch = exptime(ttl)?;
    connection.0.get(&key, touch, &|| cancel.requested()).map(item).map_err(fail)
}

/// The items under keys in one round trip, flattened: for each hit its index
/// in keys (ASCII decimal), value, flags and cas.
#[native(blocking)]
fn get_many(connection: Shared<Connection>, keys: Vec<Vec<u8>>, cancel: &Cancel) -> Result<Vec<Vec<u8>>, Failure> {
    let found = connection.0.get_many(&keys, &|| cancel.requested()).map_err(fail)?;
    let mut flat = Vec::new();
    for (index, found) in found.into_iter().enumerate() {
        if let Some(found) = found {
            flat.push(index.to_string().into_bytes());
            flat.extend(item(Some(found)));
        }
    }
    Ok(flat)
}

/// Stores value by mode (0 set, 1 add, 2 replace, 3 append, 4 prepend); cas
/// makes it a check-and-set. 0 stored, 1 not stored, 2 exists (CAS mismatch),
/// 3 not found.
#[allow(clippy::too_many_arguments)]
#[native(blocking)]
fn store(
    connection: Shared<Connection>,
    mode: i64,
    key: Vec<u8>,
    value: Vec<u8>,
    flags: i64,
    ttl: i64,
    cas: Option<BigInt>,
    cancel: &Cancel,
) -> Result<i64, Failure> {
    let mode = match mode {
        0 => Mode::Set,
        1 => Mode::Add,
        2 => Mode::Replace,
        3 => Mode::Append,
        4 => Mode::Prepend,
        _ => return Err(invalid_argument("unknown store mode")),
    };
    let flags = u32::try_from(flags).map_err(|_| invalid_argument("flags must be 0 to 2^32 - 1"))?;
    let cas = match cas {
        None => None,
        Some(cas) => Some(u64::try_from(&cas).map_err(|_| invalid_argument("a CAS version must be 0 to 2^64 - 1"))?),
    };
    let stored = connection.0.store(mode, &key, value, flags, exptime(ttl)?, cas, &|| cancel.requested());
    Ok(match stored.map_err(fail)? {
        Stored::Stored => 0,
        Stored::NotStored => 1,
        Stored::Exists => 2,
        Stored::NotFound => 3,
    })
}

/// Removes the item; false when there was none.
#[native(blocking)]
fn delete(connection: Shared<Connection>, key: Vec<u8>, cancel: &Cancel) -> Result<bool, Failure> {
    connection.0.delete(&key, &|| cancel.requested()).map_err(fail)
}

/// Sets the item's expiry; false when there is no item.
#[native(blocking)]
fn touch(connection: Shared<Connection>, key: Vec<u8>, ttl: i64, cancel: &Cancel) -> Result<bool, Failure> {
    let ttl = exptime(ttl)?.ok_or_else(|| invalid_argument("touch needs an expiry"))?;
    connection.0.touch(&key, ttl, &|| cancel.requested()).map_err(fail)
}

/// Adds delta to (or with decrement subtracts it from) the counter; its new
/// value, or none when there is no item.
#[native(blocking)]
fn count(
    connection: Shared<Connection>,
    key: Vec<u8>,
    decrement: bool,
    delta: BigInt,
    cancel: &Cancel,
) -> Result<Option<BigInt>, Failure> {
    let delta = u64::try_from(&delta).map_err(|_| invalid_argument("a counter step must be 0 to 2^64 - 1"))?;
    let value = connection.0.arithmetic(&key, decrement, delta, &|| cancel.requested()).map_err(fail)?;
    Ok(value.map(BigInt::from))
}

/// Whether a connection is held now.
#[native]
fn connected(connection: &Connection) -> bool {
    connection.0.is_connected()
}

/// How many connections were opened.
#[native]
fn connects(connection: &Connection) -> i64 {
    i64::try_from(connection.0.connects()).unwrap_or(i64::MAX)
}

/// Closes the client and releases the handle at once: a command in flight
/// fails disconnected, later ones closed.
#[native(release)]
fn close(connection: Shared<Connection>) {
    connection.0.close();
}

extension!(
    "memcached/native",
    [open, connect, get, get_many, store, delete, touch, count, connected, connects, close],
    states: [Connection]
);
