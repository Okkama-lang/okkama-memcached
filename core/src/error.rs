//! What can go wrong, as codes the Okkama wrapper turns into `MemcachedError`.
//!
//! Every variant says whether the command reached the server (see
//! README "Errors"). Messages never contain the password or a value.

use memcache::exp;
use std::fmt;
use std::io;

/// A failure of the core; `code()` is the name of the Okkama error case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A setting is out of range; nothing was sent.
    InvalidConfig(String),
    /// A key the protocol cannot carry; nothing was sent.
    InvalidKey(String),
    /// An argument out of range; nothing was sent.
    InvalidArgument(String),
    /// No connection could be opened; the command was not sent.
    ConnectFailed(String),
    /// The server refused the credentials, or asked for credentials that were
    /// not given; the command was not sent.
    AuthFailed(String),
    /// The session is closed; the command was not sent.
    Closed,
    /// No complete reply before the command deadline: the outcome is unknown.
    Timeout,
    /// The connection broke (or was closed) during the command: the outcome is
    /// unknown.
    Disconnected(String),
    /// The task was cancelled; the connection was dropped and the outcome is
    /// unknown. The host discards this result, it only ends the call early.
    Cancelled,
    /// `SERVER_ERROR object too large for cache`: nothing was stored.
    ItemTooLarge,
    /// incr/decr of a value that is not a decimal number; nothing changed.
    NotNumeric,
    /// Any other `SERVER_ERROR`: the command failed on the server.
    Server(String),
    /// `CLIENT_ERROR` or `ERROR`: the server did not accept the command.
    Rejected(String),
    /// A reply the protocol does not allow: the outcome is unknown.
    UnexpectedReply(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// The Okkama error case this failure becomes.
    pub fn code(&self) -> &'static str {
        match self {
            Error::InvalidConfig(_) => "invalid_config",
            Error::InvalidKey(_) => "invalid_key",
            Error::InvalidArgument(_) => "invalid_argument",
            Error::ConnectFailed(_) => "connect_failed",
            Error::AuthFailed(_) => "auth_failed",
            Error::Closed => "closed",
            Error::Timeout => "timeout",
            Error::Disconnected(_) => "disconnected",
            Error::Cancelled => "cancelled",
            Error::ItemTooLarge => "item_too_large",
            Error::NotNumeric => "not_numeric",
            Error::Server(_) => "server",
            Error::Rejected(_) => "rejected",
            Error::UnexpectedReply(_) => "unexpected_reply",
        }
    }

    /// The human part; empty for cases that carry nothing.
    pub fn message(&self) -> String {
        match self {
            Error::InvalidConfig(m)
            | Error::InvalidKey(m)
            | Error::InvalidArgument(m)
            | Error::ConnectFailed(m)
            | Error::AuthFailed(m)
            | Error::Disconnected(m)
            | Error::Server(m)
            | Error::Rejected(m)
            | Error::UnexpectedReply(m) => m.clone(),
            Error::Closed => "the client is closed".into(),
            Error::Timeout => "no complete reply within command_timeout".into(),
            Error::Cancelled => "cancelled".into(),
            Error::ItemTooLarge => "the server refused an item larger than its item size limit".into(),
            Error::NotNumeric => "the value is not a decimal number".into(),
        }
    }

    /// Whether the connection is still in step with the server afterwards.
    /// Errors raised before sending never reach this question.
    pub fn keeps_connection(&self) -> bool {
        matches!(self, Error::ItemTooLarge | Error::NotNumeric | Error::Server(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.message())
    }
}

impl std::error::Error for Error {}

/// An I/O failure during a command, after it may have been sent.
pub(crate) fn io_failure(error: &io::Error) -> Error {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout,
        io::ErrorKind::UnexpectedEof => Error::Disconnected("the server closed the connection".into()),
        _ => Error::Disconnected(error.to_string()),
    }
}

/// A failure of the memcache crate's meta layer during an exchange.
pub(crate) fn exchange_failure(error: exp::Error) -> Error {
    match error {
        exp::Error::Io(e) => io_failure(&e),
        exp::Error::Timeout { .. } => Error::Timeout,
        exp::Error::Ambiguous { source, .. } => exchange_failure(*source),
        exp::Error::Protocol(m) => Error::UnexpectedReply(m),
        exp::Error::Server(m) if m.contains("too large") => Error::ItemTooLarge,
        exp::Error::Server(m) => Error::Server(m),
        exp::Error::Rejected(m) if m.contains("non-numeric") => Error::NotNumeric,
        exp::Error::Rejected(m) => Error::Rejected(m),
        exp::Error::Usage(m) => Error::InvalidArgument(m.into()),
        other => Error::UnexpectedReply(other.to_string()),
    }
}

/// A command the meta layer refused to build: a bad key or argument, before
/// anything was sent.
pub(crate) fn build_failure(error: exp::Error) -> Error {
    match error {
        exp::Error::Usage(m) if m.contains("key") => Error::InvalidKey(m.into()),
        exp::Error::Usage(m) => Error::InvalidArgument(m.into()),
        other => Error::InvalidArgument(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_replies_keep_the_connection_and_the_rest_drop_it() {
        assert!(exchange_failure(exp::Error::Server("object too large for cache".into())).keeps_connection());
        assert_eq!(exchange_failure(exp::Error::Server("object too large for cache".into())), Error::ItemTooLarge);
        assert_eq!(
            exchange_failure(exp::Error::Server("out of memory storing object".into())),
            Error::Server("out of memory storing object".into())
        );
        assert_eq!(
            exchange_failure(exp::Error::Rejected("cannot increment or decrement non-numeric value".into())),
            Error::NotNumeric
        );
        assert!(Error::NotNumeric.keeps_connection());
        assert!(!exchange_failure(exp::Error::Rejected("bad command line format".into())).keeps_connection());
        assert!(!exchange_failure(exp::Error::Protocol("x".into())).keeps_connection());
        assert_eq!(exchange_failure(exp::Error::Io(io::ErrorKind::TimedOut.into())), Error::Timeout);
        assert_eq!(exchange_failure(exp::Error::Io(io::ErrorKind::WouldBlock.into())), Error::Timeout);
        assert_eq!(
            exchange_failure(exp::Error::Io(io::ErrorKind::UnexpectedEof.into())),
            Error::Disconnected("the server closed the connection".into())
        );
        assert!(!Error::Timeout.keeps_connection());
    }

    #[test]
    fn codes_are_the_okkama_case_names() {
        assert_eq!(Error::AuthFailed("x".into()).code(), "auth_failed");
        assert_eq!(Error::UnexpectedReply("x".into()).code(), "unexpected_reply");
        assert_eq!(build_failure(exp::Error::Usage("key exceeds 250 bytes on the wire")).code(), "invalid_key");
        assert_eq!(build_failure(exp::Error::Usage("opaque must be 1-32 bytes")).code(), "invalid_argument");
    }
}
