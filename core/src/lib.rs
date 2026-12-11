//! okkama-memcached-core: the memcached session logic of the okkama-memcached
//! package, over the meta-protocol layer of the `memcache` crate. Configuration,
//! connection lifecycle (lazy connect, authentication, stale-connection
//! check, never resending), deadlines, cancellation and error classification.
//! It has no Okkama SDK code; `native/` is the thin glue.

mod config;
mod error;
mod session;

pub use config::{Config, DEFAULT_VALUE_LIMIT, MAX_VALUE_LIMIT};
pub use error::{Error, Result};
pub use session::{Cancelled, Item, Mode, Session, Stored, never};
