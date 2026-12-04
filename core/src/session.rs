//! One logical client: a single connection, used by one command at a time.
//!
//! Lifecycle rules (they are the package's contract, see README "Semantics"):
//!
//! * A session connects lazily: on `connect` or on its first command. A
//!   connection is TCP, then ASCII authentication if credentials were given,
//!   then `version`; all of it within `connect_timeout`.
//! * Commands take turns (a FIFO-free gate; waiting is cancellable). Each
//!   command is built first (a bad key or argument fails before anything is
//!   sent), then written and its reply read within `command_timeout`.
//! * Before a command is sent on a connection that sat idle, a non-blocking
//!   peek checks it: a connection the server closed (restart, idle timeout) is
//!   replaced before the command is sent, so it does not become an unknown
//!   outcome.
//! * A reply that leaves the connection in step (a miss, NOT_STORED, EXISTS,
//!   NOT_FOUND, an item too large, a non-numeric counter, another
//!   SERVER_ERROR on a single command) keeps the connection.
//! * Anything else after the command may have been written (deadline, I/O
//!   error, a malformed reply, CLIENT_ERROR, cancellation, `close`) drops the
//!   connection: its position in the protocol is unknown, and so is the
//!   command's outcome. The command is **never** sent again; the next command
//!   connects anew.
//! * Cancellation (`cancelled()` turning true) is watched by a helper thread
//!   for the duration of the exchange; it shuts the socket down so the
//!   blocked read or write returns at once, and is joined before the call
//!   returns.
//! * `close` marks the session closed at once and shuts the current socket
//!   down: a command in flight fails `Disconnected`, later ones `Closed`.

use crate::config::Config;
use crate::error::{Error, Result, build_failure, exchange_failure, io_failure};
use memcache::exp::{
    self, ArithmeticMode, ArithmeticOptions, DeleteOptions, GetOptions, MetaCommand, MetaConnection, MetaResponse,
    ReturnCode, SetMode, SetOptions,
};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// How often a waiting call looks at its cancellation flag.
const POLL: Duration = Duration::from_millis(5);

/// The longest reply line of the handshake.
const HANDSHAKE_LINE: usize = 1024;

/// A cancellation request, polled from any thread while a call runs.
pub type Cancelled<'a> = &'a (dyn Fn() -> bool + Sync);

/// Never cancelled, for callers without a flag.
pub fn never() -> bool {
    false
}

/// An item as read: its value, client flags and CAS version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub value: Vec<u8>,
    pub flags: u32,
    pub cas: u64,
}

/// How a store treats the item that is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Store whatever is there (`set`).
    Set,
    /// Only if nothing is there (`add`).
    Add,
    /// Only if an item is there (`replace`).
    Replace,
    /// Bytes after the item's (`append`); keeps its flags and expiry.
    Append,
    /// Bytes before the item's (`prepend`).
    Prepend,
}

/// What a store answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    /// HD: stored.
    Stored,
    /// NS: the mode's condition failed (add over an item, replace or append of
    /// nothing).
    NotStored,
    /// EX: the CAS did not match; the item changed.
    Exists,
    /// NF: a CAS store found no item.
    NotFound,
}

struct Conn {
    meta: MetaConnection,
    /// The same socket, for shutting it down from another thread.
    socket: TcpStream,
    version: String,
}

struct Gate {
    busy: bool,
    conn: Option<Conn>,
    /// The socket of the connection a running command holds, for `close`.
    running: Option<TcpStream>,
}

/// One logical client.
pub struct Session {
    config: Config,
    gate: Mutex<Gate>,
    turn: Condvar,
    closed: AtomicBool,
    connects: AtomicU64,
}

impl Session {
    /// A session with `config`; nothing connects yet.
    pub fn new(config: Config) -> Result<Session> {
        config.validate()?;
        Ok(Session {
            config,
            gate: Mutex::new(Gate { busy: false, conn: None, running: None }),
            turn: Condvar::new(),
            closed: AtomicBool::new(false),
            connects: AtomicU64::new(0),
        })
    }

    /// Connects unless connected; the server's version.
    pub fn connect(&self, cancelled: Cancelled) -> Result<String> {
        let mut turn = self.turn(cancelled)?;
        let conn = turn.connection(self, cancelled)?;
        let version = conn.version.clone();
        turn.put_back(conn);
        Ok(version)
    }

    /// The item under `key`; `touch` also sets its expiry (`mg … T`).
    pub fn get(&self, key: &[u8], touch: Option<u32>, cancelled: Cancelled) -> Result<Option<Item>> {
        let command = get_command(key, touch)?;
        let mut responses = self.exchange(vec![command], &[ReturnCode::Va, ReturnCode::En], cancelled)?;
        item(responses.remove(0))
    }

    /// The items under `keys`, in their order (`None` for a miss), in one
    /// round trip.
    pub fn get_many(&self, keys: &[Vec<u8>], cancelled: Cancelled) -> Result<Vec<Option<Item>>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let commands = keys.iter().map(|key| get_command(key, None)).collect::<Result<Vec<_>>>()?;
        let responses = self.exchange(commands, &[ReturnCode::Va, ReturnCode::En], cancelled)?;
        responses.into_iter().map(item).collect()
    }

    /// Stores `value` under `key` by `mode`; `cas` makes it a check-and-set.
    /// `ttl` is memcached's exptime (relative seconds up to 30 days, else a
    /// Unix time); `None` stores without expiry and is required for append
    /// and prepend, which keep the item's.
    // The arguments are the store's wire fields one by one, as the native
    // glue passes them.
    #[allow(clippy::too_many_arguments)]
    pub fn store(
        &self,
        mode: Mode,
        key: &[u8],
        value: Vec<u8>,
        flags: u32,
        ttl: Option<u32>,
        cas: Option<u64>,
        cancelled: Cancelled,
    ) -> Result<Stored> {
        if value.len() > self.config.value_limit {
            return Err(Error::InvalidArgument(format!(
                "a value of {} bytes is larger than value_limit ({} bytes)",
                value.len(),
                self.config.value_limit
            )));
        }
        let concatenation = matches!(mode, Mode::Append | Mode::Prepend);
        if concatenation && (ttl.is_some() || flags != 0 || cas.is_some()) {
            return Err(Error::InvalidArgument("append and prepend keep the item's flags and expiry".into()));
        }
        if mode == Mode::Add && cas.is_some() {
            return Err(Error::InvalidArgument("add cannot compare a CAS".into()));
        }
        let mut options = SetOptions::default();
        options.mode = match mode {
            Mode::Set => SetMode::Set,
            Mode::Add => SetMode::Add,
            Mode::Replace => SetMode::Replace,
            Mode::Append => SetMode::Append,
            Mode::Prepend => SetMode::Prepend,
        };
        if !concatenation {
            options.client_flags = Some(flags);
            options.ttl = Some(ttl.unwrap_or(0));
        }
        options.compare_cas = cas;
        let command = exp::build_set(checked(key)?, value, &options).map_err(build_failure)?;
        let allowed = [ReturnCode::Hd, ReturnCode::Ns, ReturnCode::Ex, ReturnCode::Nf];
        let response = self.exchange(vec![command], &allowed, cancelled)?.remove(0);
        match response.rc() {
            ReturnCode::Hd => Ok(Stored::Stored),
            ReturnCode::Ns => Ok(Stored::NotStored),
            ReturnCode::Ex => Ok(Stored::Exists),
            ReturnCode::Nf => Ok(Stored::NotFound),
            other => Err(Error::UnexpectedReply(format!("a store answered {other:?}"))),
        }
    }

    /// Removes the item; false when there was none.
    pub fn delete(&self, key: &[u8], cancelled: Cancelled) -> Result<bool> {
        let command = exp::build_delete(checked(key)?, &DeleteOptions::default()).map_err(build_failure)?;
        let response = self.exchange(vec![command], &[ReturnCode::Hd, ReturnCode::Nf], cancelled)?.remove(0);
        match response.rc() {
            ReturnCode::Hd => Ok(true),
            ReturnCode::Nf => Ok(false),
            other => Err(Error::UnexpectedReply(format!("a delete answered {other:?}"))),
        }
    }

    /// Sets the item's expiry; false when there is no item.
    pub fn touch(&self, key: &[u8], ttl: u32, cancelled: Cancelled) -> Result<bool> {
        let mut options = GetOptions::default();
        options.value = false;
        options.touch = Some(ttl);
        let command = exp::build_get(checked(key)?, &options).map_err(build_failure)?;
        let response = self.exchange(vec![command], &[ReturnCode::Hd, ReturnCode::En], cancelled)?.remove(0);
        match response.rc() {
            ReturnCode::Hd => Ok(true),
            ReturnCode::En => Ok(false),
            other => Err(Error::UnexpectedReply(format!("a touch answered {other:?}"))),
        }
    }

    /// Adds (or with `decrement` subtracts, stopping at 0) `delta` to the
    /// decimal counter; its new value, or `None` when there is no item.
    pub fn arithmetic(&self, key: &[u8], decrement: bool, delta: u64, cancelled: Cancelled) -> Result<Option<u64>> {
        let mut options = ArithmeticOptions::default();
        options.mode = if decrement { ArithmeticMode::Decrement } else { ArithmeticMode::Increment };
        options.delta = Some(delta);
        options.return_value = true;
        let command = exp::build_arithmetic(checked(key)?, &options).map_err(build_failure)?;
        let response = self.exchange(vec![command], &[ReturnCode::Va, ReturnCode::Nf], cancelled)?.remove(0);
        match response.rc() {
            ReturnCode::Nf => Ok(None),
            ReturnCode::Va => {
                let text = response.value().unwrap_or_default();
                std::str::from_utf8(text)
                    .ok()
                    .and_then(|text| text.trim().parse::<u64>().ok())
                    .map(Some)
                    .ok_or_else(|| Error::UnexpectedReply("a counter reply is not a number".into()))
            }
            other => Err(Error::UnexpectedReply(format!("a counter answered {other:?}"))),
        }
    }

    /// Whether a connection is held now.
    pub fn is_connected(&self) -> bool {
        let gate = self.lock();
        gate.conn.is_some() || gate.running.is_some()
    }

    /// How many connections were opened.
    pub fn connects(&self) -> u64 {
        self.connects.load(Ordering::SeqCst)
    }

    /// Whether `close` was called.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Closes at once: the socket of a running command is shut down (it fails
    /// `Disconnected`), waiting and later commands fail `Closed`.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let mut gate = self.lock();
        if let Some(socket) = gate.running.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
        if let Some(conn) = gate.conn.take() {
            let _ = conn.socket.shutdown(Shutdown::Both);
        }
        drop(gate);
        self.turn.notify_all();
    }

    fn lock(&self) -> MutexGuard<'_, Gate> {
        self.gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Waits for this session's turn.
    fn turn(&self, cancelled: Cancelled) -> Result<Turn<'_>> {
        let mut gate = self.lock();
        loop {
            if self.is_closed() {
                return Err(Error::Closed);
            }
            if !gate.busy {
                gate.busy = true;
                return Ok(Turn { session: self, done: false });
            }
            if cancelled() {
                return Err(Error::Cancelled);
            }
            gate = self.turn.wait_timeout(gate, POLL).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
    }

    /// Sends `commands` in one write and reads one response each. A response
    /// whose code is not in `allowed` means the connection is out of step: it
    /// is dropped and the reply is `UnexpectedReply`.
    fn exchange(
        &self,
        commands: Vec<MetaCommand>,
        allowed: &[ReturnCode],
        cancelled: Cancelled,
    ) -> Result<Vec<MetaResponse>> {
        let mut turn = self.turn(cancelled)?;
        let mut conn = turn.connection(self, cancelled)?;
        conn.meta.set_io_timeout(Some(self.config.command_timeout));
        let socket = conn.socket.try_clone().map_err(|e| Error::Disconnected(e.to_string()))?;
        self.lock().running = Some(socket);
        let (outcome, interrupted) = watched(&conn.socket, cancelled, || {
            if commands.len() == 1 {
                conn.meta.execute(&commands[0]).map(|response| vec![response])
            } else {
                conn.meta.execute_batch(&commands)
            }
        });
        let closed_meanwhile = self.lock().running.take().is_none();
        if interrupted {
            return Err(Error::Cancelled);
        }
        if closed_meanwhile || self.is_closed() {
            return Err(Error::Disconnected("the client was closed".into()));
        }
        match outcome {
            Ok(responses) => {
                if let Some(odd) = responses.iter().find(|response| !allowed.contains(&response.rc())) {
                    return Err(Error::UnexpectedReply(format!("unexpected reply code {:?}", odd.rc())));
                }
                turn.put_back(conn);
                Ok(responses)
            }
            Err(error) => {
                let error = exchange_failure(error);
                // A failed reply in a batch leaves the later replies unread.
                if error.keeps_connection() && commands.len() == 1 {
                    turn.put_back(conn);
                }
                Err(error)
            }
        }
    }

    /// Opens a connection: TCP, authentication, version. `close` interrupts
    /// it like a cancellation; the command was not sent either way.
    fn open(&self, cancelled: Cancelled) -> Result<Conn> {
        let deadline = Instant::now() + self.config.connect_timeout;
        let stop = || cancelled() || self.is_closed();
        let socket = dial(&self.config.host, self.config.port, deadline, &stop).map_err(|e| self.stopped(e))?;
        self.connects.fetch_add(1, Ordering::SeqCst);
        let _ = socket.set_nodelay(true);
        let watch = socket.try_clone().map_err(|e| Error::ConnectFailed(e.to_string()))?;
        let (outcome, interrupted) =
            watched(&watch, &stop, || handshake(&socket, self.config.credentials.as_ref(), deadline));
        if interrupted {
            let _ = socket.shutdown(Shutdown::Both);
            return Err(self.stopped(Error::Cancelled));
        }
        let version = outcome?;
        socket.set_read_timeout(None).map_err(|e| Error::ConnectFailed(e.to_string()))?;
        socket.set_write_timeout(None).map_err(|e| Error::ConnectFailed(e.to_string()))?;
        Ok(Conn { meta: MetaConnection::from_stream(socket), socket: watch, version })
    }

    /// `Closed` when the interruption was `close`.
    fn stopped(&self, error: Error) -> Error {
        if error == Error::Cancelled && self.is_closed() { Error::Closed } else { error }
    }
}

/// The right to run one command; gives the turn back when dropped.
struct Turn<'a> {
    session: &'a Session,
    done: bool,
}

impl Turn<'_> {
    /// The open connection, checked, or a new one.
    fn connection(&mut self, session: &Session, cancelled: Cancelled) -> Result<Conn> {
        let held = session.lock().conn.take();
        if let Some(conn) = held {
            if quiet(&conn.socket) {
                return Ok(conn);
            }
            let _ = conn.socket.shutdown(Shutdown::Both);
        }
        session.open(cancelled)
    }

    /// Keeps `conn` for the next command.
    fn put_back(&mut self, conn: Conn) {
        let mut gate = self.session.lock();
        if self.session.is_closed() {
            let _ = conn.socket.shutdown(Shutdown::Both);
        } else {
            gate.conn = Some(conn);
        }
        gate.busy = false;
        self.done = true;
        drop(gate);
        self.session.turn.notify_all();
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if !self.done {
            let mut gate = self.session.lock();
            gate.busy = false;
            drop(gate);
            self.session.turn.notify_all();
        }
    }
}

/// Runs `work` while a helper thread watches `cancelled`; on a request the
/// helper shuts `socket` down, so blocked I/O returns at once. The helper is
/// joined before this returns; the flag says whether it fired.
fn watched<T>(socket: &TcpStream, cancelled: Cancelled, work: impl FnOnce() -> T) -> (T, bool) {
    if cancelled() {
        let _ = socket.shutdown(Shutdown::Both);
        return (work(), true);
    }
    let finished = AtomicBool::new(false);
    let fired = AtomicBool::new(false);
    let outcome = thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            while !finished.load(Ordering::SeqCst) {
                if cancelled() {
                    fired.store(true, Ordering::SeqCst);
                    let _ = socket.shutdown(Shutdown::Both);
                    return;
                }
                thread::park_timeout(POLL);
            }
        });
        let outcome = work();
        finished.store(true, Ordering::SeqCst);
        watcher.thread().unpark();
        outcome
    });
    (outcome, fired.load(Ordering::SeqCst))
}

/// Whether an idle connection is still in step: nothing to read and no end of
/// stream. The meta protocol is quiet between exchanges, so a pending byte or
/// EOF means the server closed or desynchronised it.
fn quiet(socket: &TcpStream) -> bool {
    if socket.set_nonblocking(true).is_err() {
        return false;
    }
    let mut probe = [0u8; 1];
    let quiet = matches!(socket.peek(&mut probe), Err(e) if e.kind() == io::ErrorKind::WouldBlock);
    socket.set_nonblocking(false).is_ok() && quiet
}

/// Resolves and connects on a helper thread (neither can be interrupted),
/// waiting for it within `deadline` and while not cancelled. A helper still
/// running after a cancellation or deadline finishes on its own and closes
/// what it opened; it never touches the cancellation flag.
fn dial(host: &str, port: u16, deadline: Instant, cancelled: Cancelled) -> Result<TcpStream> {
    let (sender, receiver) = mpsc::channel();
    let target = (host.to_owned(), port);
    thread::Builder::new()
        .name("memcached-dial".into())
        .spawn(move || {
            let _ = sender.send(connect_any(&target.0, target.1, deadline));
        })
        .map_err(|e| Error::ConnectFailed(format!("cannot start a connect thread: {e}")))?;
    loop {
        match receiver.recv_timeout(POLL) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancelled() {
                    return Err(Error::Cancelled);
                }
                if Instant::now() >= deadline {
                    return Err(Error::ConnectFailed("no connection within connect_timeout".into()));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(Error::ConnectFailed("the connect thread ended without an answer".into()));
            }
        }
    }
}

fn connect_any(host: &str, port: u16, deadline: Instant) -> Result<TcpStream> {
    let addresses =
        (host, port).to_socket_addrs().map_err(|e| Error::ConnectFailed(format!("cannot resolve {host}: {e}")))?;
    let mut last = Error::ConnectFailed(format!("{host} has no address"));
    for address in addresses {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::ConnectFailed("no connection within connect_timeout".into()));
        }
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = Error::ConnectFailed(format!("{address}: {e}")),
        }
    }
    Err(last)
}

/// Authentication (when credentials are given) and `version`, on the raw
/// socket, before `deadline`. The meta layer takes the socket over afterwards,
/// so replies are read a byte at a time and nothing is read ahead.
fn handshake(socket: &TcpStream, credentials: Option<&(String, String)>, deadline: Instant) -> Result<String> {
    let mut stream = socket;
    if let Some((user, password)) = credentials {
        let secret = format!("{user} {password}");
        let request = format!("set auth 0 0 {}\r\n{secret}\r\n", secret.len());
        arm(socket, deadline)?;
        stream.write_all(request.as_bytes()).map_err(|e| handshake_failure(&e))?;
        let line = line(socket, deadline)?;
        if line != "STORED" {
            return Err(if line.starts_with("CLIENT_ERROR") {
                Error::AuthFailed("the server refused the username and password".into())
            } else {
                Error::UnexpectedReply("unexpected answer to authentication".into())
            });
        }
    }
    arm(socket, deadline)?;
    stream.write_all(b"version\r\n").map_err(|e| handshake_failure(&e))?;
    let line = line(socket, deadline)?;
    if let Some(version) = line.strip_prefix("VERSION ") {
        return Ok(version.to_owned());
    }
    if line.starts_with("CLIENT_ERROR") {
        return Err(Error::AuthFailed(if credentials.is_some() {
            "the server refused the connection after authentication".into()
        } else {
            "the server requires authentication (username and password)".into()
        }));
    }
    Err(Error::UnexpectedReply("unexpected answer to version".into()))
}

fn handshake_failure(error: &io::Error) -> Error {
    match io_failure(error) {
        Error::Timeout => Error::ConnectFailed("no handshake answer within connect_timeout".into()),
        Error::Disconnected(m) => Error::ConnectFailed(format!("connection lost during the handshake: {m}")),
        other => other,
    }
}

fn arm(socket: &TcpStream, deadline: Instant) -> Result<()> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Error::ConnectFailed("no handshake answer within connect_timeout".into()));
    }
    socket
        .set_read_timeout(Some(remaining))
        .and_then(|_| socket.set_write_timeout(Some(remaining)))
        .map_err(|e| Error::ConnectFailed(e.to_string()))
}

/// One CRLF-terminated line, without it.
fn line(socket: &TcpStream, deadline: Instant) -> Result<String> {
    let mut stream = socket;
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        arm(socket, deadline)?;
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(Error::ConnectFailed("the server closed the connection during the handshake".into()));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(handshake_failure(&e)),
        }
        if byte[0] == b'\n' && line.last() == Some(&b'\r') {
            line.pop();
            return String::from_utf8(line)
                .map_err(|_| Error::UnexpectedReply("a handshake reply is not UTF-8".into()));
        }
        line.push(byte[0]);
        if line.len() > HANDSHAKE_LINE {
            return Err(Error::UnexpectedReply("a handshake reply is too long".into()));
        }
    }
}

/// Checks a key as the meta layer will send it: not empty, and at most 250
/// bytes on the wire, where a key with a space or control byte travels
/// base64-encoded (so at most 186 such bytes).
fn checked(key: &[u8]) -> Result<&[u8]> {
    if key.is_empty() {
        return Err(Error::InvalidKey("a key cannot be empty".into()));
    }
    let plain = key.iter().all(|&byte| byte > 0x20 && byte != 0x7f);
    let wire = if plain { key.len() } else { key.len().div_ceil(3) * 4 };
    if wire > exp::MAX_KEY_LENGTH {
        return Err(Error::InvalidKey(format!(
            "a key of {} bytes is {wire} bytes on the wire, more than 250",
            key.len()
        )));
    }
    Ok(key)
}

fn get_command(key: &[u8], touch: Option<u32>) -> Result<MetaCommand> {
    let mut options = GetOptions::default();
    options.value = true;
    options.return_client_flags = true;
    options.return_cas = true;
    options.touch = touch;
    exp::build_get(checked(key)?, &options).map_err(build_failure)
}

fn item(response: MetaResponse) -> Result<Option<Item>> {
    match response.rc() {
        ReturnCode::En => Ok(None),
        ReturnCode::Va => {
            let result = exp::parse_meta_result(response).map_err(exchange_failure)?;
            let (Some(flags), Some(cas), Some(value)) = (result.client_flags, result.cas, result.value) else {
                return Err(Error::UnexpectedReply("an item reply lacks its flags, CAS or value".into()));
            };
            Ok(Some(Item { value, flags, cas }))
        }
        other => Err(Error::UnexpectedReply(format!("a get answered {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::Arc;

    /// A scripted server: for each connection, answers each request chunk with
    /// the next canned reply; `None` means stay silent until the client goes.
    fn server(conversations: Vec<Vec<Option<&'static str>>>) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        thread::spawn(move || {
            for (index, turns) in conversations.into_iter().enumerate() {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let seen = seen.clone();
                thread::spawn(move || {
                    let mut buffer = [0u8; 65536];
                    for reply in turns {
                        let read = stream.read(&mut buffer).unwrap_or(0);
                        if read == 0 {
                            return;
                        }
                        seen.lock().unwrap().push(format!("{index}:{}", String::from_utf8_lossy(&buffer[..read])));
                        match reply {
                            Some(text) => {
                                let _ = stream.write_all(text.as_bytes());
                            }
                            None => {
                                while stream.read(&mut buffer).unwrap_or(0) > 0 {}
                                return;
                            }
                        }
                    }
                    while stream.read(&mut buffer).unwrap_or(0) > 0 {}
                });
            }
        });
        (port, log)
    }

    fn session(port: u16, command_ms: u64) -> Session {
        let mut config = Config::new("127.0.0.1", port);
        config.command_timeout = Duration::from_millis(command_ms);
        config.connect_timeout = Duration::from_millis(1000);
        Session::new(config).unwrap()
    }

    #[test]
    fn a_timeout_drops_the_connection_and_never_resends() {
        let (port, log) =
            server(vec![vec![Some("VERSION 1.6.41\r\n"), None], vec![Some("VERSION 1.6.41\r\n"), Some("HD\r\n")]]);
        let session = session(port, 200);
        let started = Instant::now();
        let error = session.store(Mode::Set, b"k", b"v".to_vec(), 0, None, None, &never).unwrap_err();
        assert_eq!(error, Error::Timeout);
        assert!(started.elapsed() < Duration::from_millis(1500));
        assert_eq!(session.store(Mode::Set, b"other", b"v".to_vec(), 0, None, None, &never), Ok(Stored::Stored));
        assert_eq!(session.connects(), 2);
        let log = log.lock().unwrap();
        assert_eq!(log.iter().filter(|line| line.contains("ms k ")).count(), 1, "{log:?}");
    }

    #[test]
    fn cancellation_interrupts_a_silent_server_at_once() {
        let (port, _) = server(vec![vec![Some("VERSION 1.6.41\r\n"), None]]);
        let session = session(port, 10_000);
        let asked = AtomicBool::new(false);
        let started = Instant::now();
        let error = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                asked.store(true, Ordering::SeqCst);
            });
            session.get(b"k", None, &|| asked.load(Ordering::SeqCst)).unwrap_err()
        });
        assert_eq!(error, Error::Cancelled);
        assert!(started.elapsed() < Duration::from_millis(1000), "{:?}", started.elapsed());
        assert!(!session.is_connected());
    }

    #[test]
    fn close_fails_the_running_command_and_every_later_one() {
        let (port, _) = server(vec![vec![Some("VERSION 1.6.41\r\n"), None]]);
        let session = session(port, 10_000);
        let error = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                session.close();
            });
            session.get(b"k", None, &never).unwrap_err()
        });
        assert_eq!(error, Error::Disconnected("the client was closed".into()));
        assert_eq!(session.get(b"k", None, &never), Err(Error::Closed));
    }

    #[test]
    fn close_interrupts_a_handshake_and_the_command_was_not_sent() {
        let (port, log) = server(vec![vec![None]]);
        let session = session(port, 10_000);
        let started = Instant::now();
        let error = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                session.close();
            });
            session.delete(b"k", &never).unwrap_err()
        });
        assert_eq!(error, Error::Closed);
        assert!(started.elapsed() < Duration::from_millis(800), "{:?}", started.elapsed());
        assert!(log.lock().unwrap().iter().all(|line| line.contains("version")), "{:?}", log.lock().unwrap());
    }

    #[test]
    fn a_dead_idle_connection_is_replaced_before_sending() {
        // The first server answers one command and hangs up.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        thread::spawn(move || {
            for (index, hang_up) in [true, false].into_iter().enumerate() {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0u8; 4096];
                let replies = ["VERSION 1.6.41\r\n", "HD\r\n"];
                for reply in replies {
                    let read = stream.read(&mut buffer).unwrap();
                    seen.lock().unwrap().push(format!("{index}:{}", String::from_utf8_lossy(&buffer[..read])));
                    stream.write_all(reply.as_bytes()).unwrap();
                }
                if hang_up {
                    drop(stream);
                } else {
                    while stream.read(&mut buffer).unwrap_or(0) > 0 {}
                }
            }
        });
        let session = session(port, 1000);
        assert_eq!(session.delete(b"a", &never), Ok(true));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(session.delete(b"b", &never), Ok(true));
        assert_eq!(session.connects(), 2);
        let log = log.lock().unwrap();
        assert!(log.iter().any(|line| line.starts_with("1:md b")), "{log:?}");
        assert!(!log.iter().any(|line| line.starts_with("0:md b")), "{log:?}");
    }

    #[test]
    fn replies_that_keep_step_keep_the_connection() {
        let (port, _) = server(vec![vec![
            Some("VERSION 1.6.41\r\n"),
            Some("SERVER_ERROR object too large for cache\r\n"),
            Some("CLIENT_ERROR cannot increment or decrement non-numeric value\r\n"),
            Some("NS\r\n"),
            Some("EX\r\n"),
            Some("NF\r\n"),
            Some("EN\r\n"),
            Some("VA 3 f7 c42\r\nabc\r\n"),
            Some("VA 0 f0 c43\r\n\r\n"),
        ]]);
        let session = session(port, 1000);
        assert_eq!(session.store(Mode::Set, b"k", vec![1; 10], 0, None, None, &never), Err(Error::ItemTooLarge));
        assert_eq!(session.arithmetic(b"k", false, 1, &never), Err(Error::NotNumeric));
        assert_eq!(session.store(Mode::Add, b"k", b"v".to_vec(), 0, None, None, &never), Ok(Stored::NotStored));
        assert_eq!(session.store(Mode::Set, b"k", b"v".to_vec(), 0, None, Some(9), &never), Ok(Stored::Exists));
        assert_eq!(session.store(Mode::Set, b"k", b"v".to_vec(), 0, None, Some(9), &never), Ok(Stored::NotFound));
        assert_eq!(session.get(b"k", None, &never), Ok(None));
        assert_eq!(session.get(b"k", None, &never), Ok(Some(Item { value: b"abc".to_vec(), flags: 7, cas: 42 })));
        assert_eq!(session.get(b"k", None, &never), Ok(Some(Item { value: Vec::new(), flags: 0, cas: 43 })));
        assert_eq!(session.connects(), 1);
    }

    #[test]
    fn a_malformed_reply_drops_the_connection() {
        let (port, _) = server(vec![
            vec![Some("VERSION 1.6.41\r\n"), Some("BOGUS\r\n")],
            vec![Some("VERSION 1.6.41\r\n"), Some("HD\r\n")],
        ]);
        let session = session(port, 1000);
        assert!(matches!(session.delete(b"k", &never), Err(Error::UnexpectedReply(_))));
        assert_eq!(session.delete(b"k", &never), Ok(true));
        assert_eq!(session.connects(), 2);
    }

    #[test]
    fn authentication_is_sent_first_and_a_refusal_is_typed() {
        let (port, log) = server(vec![
            vec![Some("STORED\r\n"), Some("VERSION 1.6.41\r\n")],
            vec![Some("CLIENT_ERROR authentication failure\r\n")],
        ]);
        let mut config = Config::new("127.0.0.1", port);
        config.credentials = Some(("app".into(), "secret".into()));
        let session = Session::new(config.clone()).unwrap();
        assert_eq!(session.connect(&never), Ok("1.6.41".into()));
        assert!(log.lock().unwrap()[0].starts_with("0:set auth 0 0 10\r\napp secret\r\n"));
        let other = Session::new(config).unwrap();
        let error = other.connect(&never).unwrap_err();
        assert_eq!(error.code(), "auth_failed");
        assert!(!error.message().contains("secret"));
    }

    #[test]
    fn invalid_input_is_refused_before_anything_is_sent() {
        let (port, log) = server(vec![vec![Some("VERSION 1.6.41\r\n")]]);
        let session = session(port, 1000);
        let long = vec![b'k'; 251];
        assert_eq!(session.get(&long, None, &never).unwrap_err().code(), "invalid_key");
        assert_eq!(session.get(&[b' '; 187], None, &never).unwrap_err().code(), "invalid_key");
        assert_eq!(session.get(b"", None, &never).unwrap_err().code(), "invalid_key");
        assert_eq!(
            session.store(Mode::Set, b"k", vec![0; (1 << 20) + 1], 0, None, None, &never).unwrap_err().code(),
            "invalid_argument"
        );
        assert_eq!(
            session.store(Mode::Append, b"k", b"x".to_vec(), 0, Some(5), None, &never).unwrap_err().code(),
            "invalid_argument"
        );
        assert_eq!(session.connects(), 0);
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    fn keys_are_checked_as_they_travel() {
        assert!(checked(&[b'k'; 250]).is_ok());
        assert!(checked(&[b'k'; 251]).is_err());
        assert!(checked(b"with space").is_ok());
        assert!(checked(&[b' '; 186]).is_ok());
        assert!(checked(&[b' '; 187]).is_err());
        assert!(checked("caf\u{e9}".as_bytes()).is_ok());
        assert!(checked(b"").is_err());
    }

    #[test]
    fn connect_failures_are_typed() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let session = session(port, 1000);
        assert_eq!(session.connect(&never).unwrap_err().code(), "connect_failed");
        let mut config = Config::new("unknown-host.invalid", 11211);
        config.connect_timeout = Duration::from_millis(2000);
        assert_eq!(Session::new(config).unwrap().connect(&never).unwrap_err().code(), "connect_failed");
    }
}
