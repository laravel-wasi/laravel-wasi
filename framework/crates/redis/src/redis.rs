//! The implementation of `laravel::redis`. The `laravel-rust` package documents this module.

mod commands;
mod connection;
mod message;
mod pending;
mod subscription;

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use crate::Result;
use crate::config::redis::{ConnectionConfig, Redis as RedisConfig};
use crate::container::Inject;

pub use self::commands::{
    decr, del, exists, expire, get, hdel, hget, hgetall, hset, incr, llen, lpop, lpush, lrange, rpop, rpush, sadd, set,
    set_ex, set_nx, sismember, smembers, srem, ttl, zadd, zrange, zrem, zscore,
};
pub use self::connection::Connection;
pub use self::message::Message;
pub use self::pending::{PendingCommand, PendingScript};
pub use self::subscription::Subscription;
/// The `redis` crate, re-exported so applications use the framework's version of its pipelines, scripts, values,
/// and errors.
pub use ::redis as client;
/// Typed methods for Redis commands, such as `get`, `set_ex`, `incr`, and `hgetall`, on any [`Connection`].
///
/// Each method returns a fixed type. For example, `get` returns `Option<String>`. For other return types, such as
/// bytes, use [`client::AsyncCommands`].
pub use ::redis::AsyncTypedCommands as Commands;

/// The application's Redis connections, by name. Registration and lookup never open a connection.
///
/// Resolve it with [`manager`] or inject it with `Inject<RedisManager>`.
pub struct RedisManager {
    default: String,
    registry: Mutex<Registry>,
}

struct Registry {
    definitions: BTreeMap<String, ConnectionConfig>,
    connections: BTreeMap<String, Connection>,
}

impl RedisManager {
    /// Build a manager from configuration, without connecting.
    pub fn new(config: &RedisConfig) -> Self {
        Self {
            default: config.default.clone(),
            registry: Mutex::new(Registry {
                definitions: config.connections.clone(),
                connections: BTreeMap::new(),
            }),
        }
    }

    /// Get the default connection, named by `config.redis.default`, without opening it.
    ///
    /// # Errors
    ///
    /// Fails when the default connection isn't defined, or when its configuration is invalid.
    pub fn default_connection(&self) -> Result<Connection> {
        self.connection(&self.default)
    }

    /// Get a connection by name, without opening it. Every lookup of a name shares one connection.
    ///
    /// # Errors
    ///
    /// Fails when the name isn't defined, or when its configuration is invalid, such as a URL that doesn't parse or
    /// a cluster with a database other than 0.
    pub fn connection(&self, name: &str) -> Result<Connection> {
        let mut registry = self.lock();
        if let Some(connection) = registry.connections.get(name) {
            return Ok(connection.clone());
        }

        let config = registry
            .definitions
            .get(name)
            .ok_or_else(|| crate::error::fail(format!("Redis connection `{name}` isn't defined")))?;
        let connection = Connection::new(name, config)?;
        registry.connections.insert(name.to_owned(), connection.clone());

        Ok(connection)
    }

    /// Add a connection, or replace the connection that has the same name, for future lookups. Handles to a
    /// replaced connection keep working, and the replaced connection closes once they're all dropped.
    ///
    /// ```no_run
    /// # async fn example() {
    /// use laravel::config::redis::ConnectionConfig;
    ///
    /// laravel::redis::manager().add_connection(
    ///     "reports",
    ///     ConnectionConfig::new("redis://reports.internal:6379"),
    /// );
    /// # }
    /// ```
    pub fn add_connection(&self, name: impl Into<String>, config: ConnectionConfig) {
        let name = name.into();
        let old = {
            let mut registry = self.lock();
            let old = registry.connections.remove(&name);
            registry.definitions.insert(name, config);
            old
        };
        drop(old);
    }

    /// Unregister a connection, so later lookups of `name` fail. Existing handles keep working, and the
    /// connection closes once they're all dropped. An unknown name does nothing.
    pub fn remove_connection(&self, name: &str) {
        let old = {
            let mut registry = self.lock();
            registry.definitions.remove(name);
            registry.connections.remove(name)
        };
        drop(old);
    }

    /// Replace a connection with a fresh one for future lookups. Existing handles keep working, and the old
    /// connection closes once they're all dropped. An unknown name does nothing.
    pub fn purge(&self, name: &str) {
        let old = self.lock().connections.remove(name);
        drop(old);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl std::fmt::Debug for RedisManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<String> = self.lock().definitions.keys().cloned().collect();
        f.debug_struct("RedisManager")
            .field("default", &self.default)
            .field("connections", &names)
            .finish()
    }
}

/// Resolve the application's Redis manager from its context.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
#[must_use]
pub fn manager() -> Inject<RedisManager> {
    crate::container::built("laravel::redis::manager()")
}

/// Get the default connection, named by `config.redis.default`, without opening it.
///
/// # Errors
///
/// Fails when the default connection isn't defined, or when its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn default_connection() -> Result<Connection> {
    manager().default_connection()
}

/// Get a connection by name, without opening it. See [`RedisManager::connection`].
///
/// # Errors
///
/// Fails when the name isn't defined, or when its configuration is invalid.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn connection(name: &str) -> Result<Connection> {
    manager().connection(name)
}

/// A lifetime in whole milliseconds, as `PX` and `PEXPIRE` take it. It's at least one, since Redis rejects zero.
pub fn milliseconds(lifetime: std::time::Duration) -> u64 {
    // Redis rejects lifetimes that overflow a signed 64-bit time once added to now, so cap them at millions of years...
    const LONGEST: u64 = i64::MAX as u64 / 2;

    u64::try_from(lifetime.as_millis())
        .unwrap_or(u64::MAX)
        .clamp(1, LONGEST)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::milliseconds;

    #[test]
    fn lifetimes_are_whole_milliseconds_redis_accepts() {
        assert_eq!(milliseconds(Duration::ZERO), 1);
        assert_eq!(milliseconds(Duration::from_micros(1_500)), 1);
        assert_eq!(milliseconds(Duration::from_secs(60)), 60_000);
        assert_eq!(milliseconds(Duration::MAX), i64::MAX as u64 / 2);
    }
}
