//! Live tests against the memcached servers of scripts/memcached-up.sh.
//!
//!     . scripts/test-env.sh && scripts/memcached-up.sh
//!     cargo test --manifest-path core/Cargo.toml --locked --test live -- --test-threads 1
//!
//! The restart and pause tests disturb the shared server, so the suite runs on
//! one thread. Without MEMCACHED_PORT the tests are skipped, unless
//! MEMCACHED_TEST_REQUIRED=1 (CI) makes that a failure.

use okkama_memcached_core::{Config, Error, Item, Mode, Session, Stored, never};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn port(name: &str) -> Option<u16> {
    match env(name) {
        Some(port) => Some(port.parse().expect("a port number")),
        None if env("MEMCACHED_TEST_REQUIRED").as_deref() == Some("1") => panic!("{name} is required"),
        None => None,
    }
}

fn config(port: u16) -> Config {
    let mut config = Config::new(env("MEMCACHED_HOST").unwrap_or_else(|| "127.0.0.1".into()), port);
    config.command_timeout = Duration::from_millis(1500);
    config.connect_timeout = Duration::from_secs(3);
    config
}

fn plain() -> Option<Session> {
    port("MEMCACHED_PORT").map(|port| Session::new(config(port)).unwrap())
}

/// A key no other test or run uses.
fn key(name: &str) -> Vec<u8> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("live:{name}:{nanos}:{}", SERIAL.fetch_add(1, Ordering::SeqCst)).into_bytes()
}

fn run(command: &str) {
    let status = Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("run a server command");
    assert!(status.success(), "{command} failed");
}

fn set(session: &Session, key: &[u8], value: &[u8]) {
    assert_eq!(session.store(Mode::Set, key, value.to_vec(), 0, None, None, &never), Ok(Stored::Stored));
}

#[test]
fn storage_commands_and_their_conditions() {
    let Some(session) = plain() else { return };
    assert!(session.connect(&never).unwrap().starts_with("1."));
    let k = key("store");
    assert_eq!(session.store(Mode::Replace, &k, b"x".to_vec(), 0, None, None, &never), Ok(Stored::NotStored));
    assert_eq!(session.store(Mode::Append, &k, b"x".to_vec(), 0, None, None, &never), Ok(Stored::NotStored));
    assert_eq!(session.store(Mode::Add, &k, b"one".to_vec(), 7, None, None, &never), Ok(Stored::Stored));
    assert_eq!(session.store(Mode::Add, &k, b"two".to_vec(), 0, None, None, &never), Ok(Stored::NotStored));
    assert_eq!(session.store(Mode::Replace, &k, b"two".to_vec(), 9, None, None, &never), Ok(Stored::Stored));
    assert_eq!(session.store(Mode::Append, &k, b">".to_vec(), 0, None, None, &never), Ok(Stored::Stored));
    assert_eq!(session.store(Mode::Prepend, &k, b"<".to_vec(), 0, None, None, &never), Ok(Stored::Stored));
    let item = session.get(&k, None, &never).unwrap().unwrap();
    assert_eq!(item.value, b"<two>");
    assert_eq!(item.flags, 9, "append and prepend keep the flags");
    assert_eq!(session.delete(&k, &never), Ok(true));
    assert_eq!(session.delete(&k, &never), Ok(false));
    assert_eq!(session.get(&k, None, &never), Ok(None));
    assert_eq!(session.connects(), 1);
}

#[test]
fn a_miss_is_not_an_empty_value_and_values_are_binary() {
    let Some(session) = plain() else { return };
    let empty = key("empty");
    set(&session, &empty, b"");
    assert_eq!(session.get(&empty, None, &never).unwrap().map(|item| item.value), Some(Vec::new()));
    assert_eq!(session.get(&key("never-set"), None, &never), Ok(None));
    let binary: Vec<u8> = (0..=255u8).chain([13, 10, 13, 10, 0]).collect();
    let k = key("binary");
    assert_eq!(session.store(Mode::Set, &k, binary.clone(), u32::MAX, None, None, &never), Ok(Stored::Stored));
    let item = session.get(&k, None, &never).unwrap().unwrap();
    assert_eq!(item.value, binary);
    assert_eq!(item.flags, u32::MAX);
    // A key with spaces and control bytes travels base64-encoded.
    let odd = [b"live:odd key\r\n\t".as_slice(), &key("odd")].concat();
    set(&session, &odd, b"odd");
    assert_eq!(session.get(&odd, None, &never).unwrap().unwrap().value, b"odd");
    let unicode = [key("unicode"), "caf\u{e9}".as_bytes().to_vec()].concat();
    set(&session, &unicode, b"u");
    assert_eq!(session.get(&unicode, None, &never).unwrap().unwrap().value, b"u");
}

#[test]
fn multi_get_answers_in_order_with_misses() {
    let Some(session) = plain() else { return };
    let keys: Vec<Vec<u8>> = (0..300).map(|i| key(&format!("many{i}"))).collect();
    for (i, k) in keys.iter().enumerate().filter(|(i, _)| i % 3 != 0) {
        set(&session, k, format!("v{i}").as_bytes());
    }
    let mut asked = keys.clone();
    asked.push(keys[1].clone());
    let items = session.get_many(&asked, &never).unwrap();
    assert_eq!(items.len(), 301);
    for (i, item) in items.iter().take(300).enumerate() {
        match item {
            Some(item) => assert_eq!(item.value, format!("v{i}").as_bytes()),
            None => assert_eq!(i % 3, 0),
        }
    }
    assert_eq!(items[300].as_ref().unwrap().value, b"v1");
    assert_eq!(session.get_many(&[], &never), Ok(Vec::new()));
}

#[test]
fn check_and_set_detects_a_change_and_a_removal() {
    let Some(session) = plain() else { return };
    let other = plain().unwrap();
    let k = key("cas");
    set(&session, &k, b"1");
    let read = session.get(&k, None, &never).unwrap().unwrap();
    assert_eq!(session.store(Mode::Set, &k, b"2".to_vec(), 0, None, Some(read.cas), &never), Ok(Stored::Stored));
    assert_eq!(session.store(Mode::Set, &k, b"3".to_vec(), 0, None, Some(read.cas), &never), Ok(Stored::Exists));
    let fresh = session.get(&k, None, &never).unwrap().unwrap();
    assert_ne!(fresh.cas, read.cas);
    set(&other, &k, b"changed elsewhere");
    assert_eq!(session.store(Mode::Set, &k, b"4".to_vec(), 0, None, Some(fresh.cas), &never), Ok(Stored::Exists));
    assert_eq!(other.delete(&k, &never), Ok(true));
    assert_eq!(session.store(Mode::Set, &k, b"5".to_vec(), 0, None, Some(fresh.cas), &never), Ok(Stored::NotFound));
    assert_eq!(session.store(Mode::Replace, &k, b"6".to_vec(), 0, None, Some(1), &never), Ok(Stored::NotFound));
}

#[test]
fn counters_wrap_floor_and_refuse_text() {
    let Some(session) = plain() else { return };
    let k = key("counter");
    assert_eq!(session.arithmetic(&k, false, 1, &never), Ok(None));
    set(&session, &k, b"10");
    assert_eq!(session.arithmetic(&k, false, 5, &never), Ok(Some(15)));
    assert_eq!(session.arithmetic(&k, true, 100, &never), Ok(Some(0)));
    set(&session, &k, u64::MAX.to_string().as_bytes());
    assert_eq!(session.arithmetic(&k, false, 2, &never), Ok(Some(1)));
    let text = key("text");
    set(&session, &text, b"abc");
    assert_eq!(session.arithmetic(&text, false, 1, &never), Err(Error::NotNumeric));
    assert_eq!(session.get(&text, None, &never).unwrap().unwrap().value, b"abc");
    assert_eq!(session.connects(), 1, "a non-numeric counter keeps the connection");
}

#[test]
fn relative_and_absolute_expiry() {
    let Some(session) = plain() else { return };
    let relative = key("ttl-relative");
    let absolute = key("ttl-absolute");
    let touched = key("ttl-touched");
    let kept = key("ttl-kept");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as u32;
    assert_eq!(session.store(Mode::Set, &relative, b"r".to_vec(), 0, Some(1), None, &never), Ok(Stored::Stored));
    assert_eq!(session.store(Mode::Set, &absolute, b"a".to_vec(), 0, Some(now + 2), None, &never), Ok(Stored::Stored));
    assert_eq!(session.store(Mode::Set, &touched, b"t".to_vec(), 0, Some(1), None, &never), Ok(Stored::Stored));
    assert_eq!(session.store(Mode::Set, &kept, b"k".to_vec(), 0, Some(2), None, &never), Ok(Stored::Stored));
    assert_eq!(session.touch(&touched, 60, &never), Ok(true));
    assert!(session.get(&kept, Some(60), &never).unwrap().is_some(), "get and touch");
    assert_eq!(session.touch(&key("missing"), 60, &never), Ok(false));
    thread::sleep(Duration::from_millis(3200));
    assert_eq!(session.get(&relative, None, &never), Ok(None));
    assert_eq!(session.get(&absolute, None, &never), Ok(None));
    assert!(session.get(&touched, None, &never).unwrap().is_some());
    assert!(session.get(&kept, None, &never).unwrap().is_some());
    // An absolute time in the past expires the item at once.
    let past = key("ttl-past");
    assert_eq!(session.store(Mode::Set, &past, b"p".to_vec(), 0, Some(now - 3600), None, &never), Ok(Stored::Stored));
    assert_eq!(session.get(&past, None, &never), Ok(None));
}

#[test]
fn values_near_the_item_size_limit() {
    let Some(port) = port("MEMCACHED_PORT") else { return };
    let mut config = config(port);
    config.value_limit = 4 << 20;
    let session = Session::new(config).unwrap();
    let k = key("large");
    // memcached -I 1m: the item (key, header and value) must fit in 1 MiB.
    let fits = vec![0x5a; (1 << 20) - 512];
    set(&session, &k, &fits);
    assert_eq!(session.get(&k, None, &never).unwrap().unwrap().value.len(), fits.len());
    let refused = session.store(Mode::Set, &k, vec![0x5b; (1 << 20) + 1], 0, None, None, &never);
    assert_eq!(refused, Err(Error::ItemTooLarge));
    // memcached removes the old item when it refuses a too large set.
    assert_eq!(session.get(&k, None, &never), Ok(None));
    let huge = session.store(Mode::Set, &k, vec![0x5c; 3 << 20], 0, None, None, &never);
    assert_eq!(huge, Err(Error::ItemTooLarge));
    set(&session, &k, b"after");
    assert_eq!(session.get(&k, None, &never).unwrap().unwrap().value, b"after");
    assert_eq!(session.connects(), 1, "the connection stays in step after a refusal");
}

#[test]
fn concurrent_threads_take_turns_on_one_connection() {
    let Some(session) = plain() else { return };
    let k = key("concurrent");
    set(&session, &k, b"0");
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..100 {
                    session.arithmetic(&k, false, 1, &never).unwrap().unwrap();
                }
            });
        }
    });
    assert_eq!(session.arithmetic(&k, false, 0, &never), Ok(Some(800)));
    assert_eq!(session.connects(), 1);
}

#[test]
fn a_restarted_server_is_reconnected_before_the_next_command() {
    let (Some(session), Some(restart)) = (plain(), env("MEMCACHED_RESTART")) else { return };
    let k = key("restart");
    set(&session, &k, b"before");
    run(&restart);
    wait_until_up(&session);
    // The idle connection was closed by the restart; the check replaces it
    // before the command is sent, so the command is not an unknown outcome.
    assert_eq!(session.get(&k, None, &never), Ok(None), "a restart empties the cache");
    set(&session, &k, b"after");
    assert!(session.connects() >= 2);
}

fn wait_until_up(session: &Session) {
    let probe = Session::new(config(port("MEMCACHED_PORT").unwrap())).unwrap();
    let started = Instant::now();
    while probe.connect(&never).is_err() {
        assert!(started.elapsed() < Duration::from_secs(20), "the server did not come back");
        thread::sleep(Duration::from_millis(100));
    }
    let _ = session;
}

#[test]
fn a_frozen_server_times_out_and_cancellation_is_prompt() {
    let (Some(session), Some(pause), Some(resume)) = (plain(), env("MEMCACHED_PAUSE"), env("MEMCACHED_RESUME")) else {
        return;
    };
    let k = key("frozen");
    set(&session, &k, b"v");
    run(&pause);
    let started = Instant::now();
    // An append, not a set: a resend would append twice, which the value shows.
    let timed_out = session.store(Mode::Append, &k, b"w".to_vec(), 0, None, None, &never);
    let waited = started.elapsed();
    let asked = AtomicBool::new(false);
    let started = Instant::now();
    let cancelled = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(100));
            asked.store(true, Ordering::SeqCst);
        });
        session.get(&k, None, &|| asked.load(Ordering::SeqCst))
    });
    let cancel_wait = started.elapsed();
    run(&resume);
    assert_eq!(timed_out, Err(Error::Timeout));
    assert!(waited >= Duration::from_millis(1400) && waited < Duration::from_millis(3000), "{waited:?}");
    // The connect after the timeout waits on the frozen server too; the
    // cancellation ends that wait.
    assert_eq!(cancelled, Err(Error::Cancelled));
    assert!(cancel_wait < Duration::from_millis(800), "{cancel_wait:?}");
    // The outcome of the timed-out append is unknown: it ran once or not at
    // all. A resend would leave "vww".
    let after = session.get(&k, None, &never).unwrap().unwrap();
    assert!(after.value == b"v" || after.value == b"vw", "{:?}", String::from_utf8_lossy(&after.value));
    assert!(session.connects() >= 2);
}

#[test]
fn authentication() {
    let Some(port) = port("MEMCACHED_AUTH_PORT") else { return };
    let user = env("MEMCACHED_USER").unwrap();
    let password = env("MEMCACHED_PASSWORD").unwrap();
    let mut good = config(port);
    good.credentials = Some((user.clone(), password.clone()));
    let session = Session::new(good).unwrap();
    let k = key("auth");
    set(&session, &k, b"secret value");
    assert_eq!(session.get(&k, None, &never).unwrap().map(|Item { value, .. }| value), Some(b"secret value".to_vec()));
    let mut wrong = config(port);
    wrong.credentials = Some((user, "not-the-password".into()));
    let error = Session::new(wrong).unwrap().connect(&never).unwrap_err();
    assert_eq!(error.code(), "auth_failed");
    assert!(!error.message().contains("not-the-password"));
    let error = Session::new(config(port)).unwrap().get(&k, None, &never).unwrap_err();
    assert_eq!(error.code(), "auth_failed");
}
