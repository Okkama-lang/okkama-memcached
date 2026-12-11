//! How to reach a server and the limits a session keeps.

use crate::error::{Error, Result};
use std::time::Duration;

/// memcached's default item size limit (`-I`), 1 MiB.
pub const DEFAULT_VALUE_LIMIT: usize = 1 << 20;

/// The largest value limit a session accepts, memcached's own ceiling (1 GiB).
pub const MAX_VALUE_LIMIT: usize = 1 << 30;

/// Settings of one session.
#[derive(Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    /// ASCII authentication (memcached `-Y`): sent as a `set` of
    /// "username password" before anything else.
    pub credentials: Option<(String, String)>,
    /// Bounds DNS, TCP connect, authentication and the version handshake.
    pub connect_timeout: Duration,
    /// Bounds each command from its first byte written to its last byte read.
    pub command_timeout: Duration,
    /// The largest value sent; larger ones are refused before sending.
    pub value_limit: usize,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.credentials.as_ref().map(|(user, _)| user))
            .field("password", &self.credentials.as_ref().map(|_| "<redacted>"))
            .field("connect_timeout", &self.connect_timeout)
            .field("command_timeout", &self.command_timeout)
            .field("value_limit", &self.value_limit)
            .finish()
    }
}

impl Config {
    /// host:port with the defaults: no credentials, 5 s deadlines, 1 MiB values.
    pub fn new(host: impl Into<String>, port: u16) -> Config {
        Config {
            host: host.into(),
            port,
            credentials: None,
            connect_timeout: Duration::from_secs(5),
            command_timeout: Duration::from_secs(5),
            value_limit: DEFAULT_VALUE_LIMIT,
        }
    }

    /// Checks every setting; `InvalidConfig` names the first one out of range.
    pub fn validate(&self) -> Result<()> {
        let invalid = |message: &str| Err(Error::InvalidConfig(message.into()));
        if self.host.is_empty() || self.host.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return invalid("host must be a non-empty name or address");
        }
        if self.port == 0 {
            return invalid("port must be 1..65535");
        }
        if self.connect_timeout.is_zero() || self.command_timeout.is_zero() {
            return invalid("connect_timeout and command_timeout must be positive");
        }
        if self.value_limit == 0 || self.value_limit > MAX_VALUE_LIMIT {
            return invalid("value_limit must be 1 byte to 1 GiB");
        }
        if let Some((user, password)) = &self.credentials {
            // memcached's auth file holds "user:password" lines and the
            // handshake sends "user password": neither may hold a space, a
            // colon or a control character.
            let word = |text: &str| {
                !text.is_empty() && text.chars().all(|c| !c.is_whitespace() && !c.is_control() && c != ':')
            };
            if !word(user) {
                return invalid("username must be non-empty, without spaces, colons or control characters");
            }
            if !word(password) {
                return invalid("password must be non-empty, without spaces, colons or control characters");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_ranges_are_checked() {
        assert!(Config::new("localhost", 11211).validate().is_ok());
        assert!(Config::new("", 11211).validate().is_err());
        assert!(Config::new("a b", 11211).validate().is_err());
        assert!(Config::new("localhost", 0).validate().is_err());
        let mut config = Config::new("localhost", 11211);
        config.command_timeout = Duration::ZERO;
        assert!(config.validate().is_err());
        let mut config = Config::new("localhost", 11211);
        config.value_limit = MAX_VALUE_LIMIT + 1;
        assert!(config.validate().is_err());
        for (user, password) in [("app", "pass word"), ("a:b", "secret"), ("app", ""), ("", "secret"), ("app", "x\n")] {
            let mut config = Config::new("localhost", 11211);
            config.credentials = Some((user.into(), password.into()));
            assert!(config.validate().is_err(), "{user:?} {password:?}");
        }
    }

    #[test]
    fn debug_never_shows_the_password() {
        let mut config = Config::new("localhost", 11211);
        config.credentials = Some(("app".into(), "s3cret-value".into()));
        let shown = format!("{config:?}");
        assert!(!shown.contains("s3cret-value"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
    }
}
