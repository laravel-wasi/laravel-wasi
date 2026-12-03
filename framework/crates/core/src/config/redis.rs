//! The `redis` configuration section, which holds the named Redis connections.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use jiff::ZonedDateTimeArithmetic;

use super::Env;
use crate::time::ExactDuration;

/// The named Redis connections, each to one server or to a cluster.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | None | `default` |
/// | `connections["default"]` | `REDIS_URL`, `REDIS_DB` | `redis://127.0.0.1:6379`, database 0 |
/// | `connections["cache"]` | `REDIS_URL`, `REDIS_CACHE_DB` | `redis://127.0.0.1:6379`, database 1 |
///
/// The connections need the `redis` feature. Reading the configuration doesn't open any
/// connection.
///
/// ```
/// use laravel::config::redis::{ConnectionConfig, Redis};
/// use laravel::config::{self, Env};
///
/// #[config::section]
/// fn redis(env: &Env) -> Redis {
///     let mut redis = Redis::from_env(env);
///
///     redis.add_connection(
///         "reports",
///         ConnectionConfig::new("redis://reports.internal:6379").database(2),
///     );
///
///     redis
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Redis {
    /// The name of the connection that `laravel::redis::default_connection()` uses.
    pub default: String,
    /// The connections, keyed by name.
    pub connections: BTreeMap<String, ConnectionConfig>,
}

const LOCAL_URL: &str = "redis://127.0.0.1:6379";

impl Default for Redis {
    fn default() -> Self {
        Self::on_server(LOCAL_URL, Some(0), Some(1))
    }
}

impl Redis {
    /// Reads the section from the environment, starting from its defaults.
    ///
    /// When `REDIS_URL` names a database, such as the `2` in `redis://redis.internal:6379/2`, both
    /// connections use that database, and `REDIS_DB` and `REDIS_CACHE_DB` are ignored.
    pub fn from_env(env: &Env) -> Self {
        let url: String = env.get("REDIS_URL").unwrap_or_else(|| LOCAL_URL.into());
        if selects_database(&url) {
            return Self::on_server(&url, None, None);
        }

        let database = env.get("REDIS_DB").unwrap_or(0);
        let cache_database = env.get("REDIS_CACHE_DB").unwrap_or(1);

        Self::on_server(&url, Some(database), Some(cache_database))
    }

    fn on_server(url: &str, database: Option<u32>, cache_database: Option<u32>) -> Self {
        let connection = |database: Option<u32>| ConnectionConfig {
            database,
            ..ConnectionConfig::new(url)
        };
        let mut redis = Self {
            default: "default".into(),
            connections: BTreeMap::new(),
        };
        redis.add_connection("default", connection(database));
        redis.add_connection("cache", connection(cache_database));

        redis
    }

    /// Adds a named connection, replacing any connection with the same name.
    ///
    /// ```
    /// use laravel::config::redis::{ConnectionConfig, Redis};
    ///
    /// let mut redis = Redis::default();
    /// redis.add_connection("reports", ConnectionConfig::new("redis://reports.internal:6379"));
    /// ```
    pub fn add_connection(&mut self, name: impl Into<String>, connection: ConnectionConfig) -> &mut Self {
        self.connections.insert(name.into(), connection);

        self
    }
}

fn selects_database(url: &str) -> bool {
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };

    if url.scheme().ends_with("unix") {
        url.query_pairs().any(|(name, _)| name == "db")
    } else {
        !url.path().trim_matches('/').is_empty()
    }
}

/// A Redis connection: what it connects to, its database, and its timeouts.
///
/// The `Debug` output redacts the source, which may contain credentials.
///
/// ```
/// use laravel::config::redis::ConnectionConfig;
/// use laravel::time::ToSpan;
///
/// let mut connection =
///     ConnectionConfig::new("rediss://app:secret@redis.internal:6380").database(2);
///
/// connection.response_timeout = Some(10.seconds().into());
/// ```
#[derive(Debug, Clone)]
pub struct ConnectionConfig {
    /// What the connection connects to, as one server's URL or as a cluster's nodes.
    pub source: Source,
    /// The database to select instead of the URL's database. A cluster has only database 0.
    pub database: Option<u32>,
    /// How long opening a connection may take. The default is 1 second.
    pub connect_timeout: ExactDuration,
    /// How long a command may wait for its response, or `None` to wait without a limit. The
    /// default is 5 seconds.
    ///
    /// The timeout doesn't apply to [dedicated connections](crate::redis::Connection::dedicated),
    /// which blocking commands use.
    pub response_timeout: Option<ExactDuration>,
}

impl ConnectionConfig {
    /// Returns a connection to one server, such as `redis://127.0.0.1:6379/0`. The application
    /// parses the URL when the connection is looked up.
    ///
    /// A `redis://` URL connects over TCP, a `rediss://` URL connects over TLS, and a URL such as
    /// `redis+unix:///path/to/redis.sock` connects over a Unix socket. The URL's path selects the
    /// database, unless [`database`](Self::database) sets it.
    pub fn new(url: impl Into<String>) -> Self {
        Self::from_source(Source::Url(url.into()))
    }

    /// Returns a connection to a Redis Cluster through any of its nodes, such as
    /// `redis://10.0.0.1:6379`.
    ///
    /// ```
    /// use laravel::config::redis::ConnectionConfig;
    ///
    /// let config = ConnectionConfig::cluster([
    ///     "redis://10.0.0.1:6379",
    ///     "redis://10.0.0.2:6379",
    /// ]);
    /// ```
    pub fn cluster(nodes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::from_source(Source::Cluster(nodes.into_iter().map(Into::into).collect()))
    }

    const fn from_source(source: Source) -> Self {
        Self {
            source,
            database: None,
            connect_timeout: ExactDuration::new(Duration::from_secs(1)),
            response_timeout: Some(ExactDuration::new(Duration::from_secs(5))),
        }
    }

    /// Selects a database instead of the URL's database.
    #[must_use]
    pub const fn database(mut self, database: u32) -> Self {
        self.database = Some(database);

        self
    }

    /// Sets how long opening a connection may take, such as `3.seconds()`. The default is 1
    /// second.
    #[must_use]
    pub fn connect_timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.connect_timeout = crate::clock::exact_duration(timeout).into();

        self
    }

    /// Sets how long a command may wait for its response, such as `10.seconds()`. The default is
    /// 5 seconds.
    ///
    /// ```
    /// use laravel::config::redis::ConnectionConfig;
    /// use laravel::time::ToSpan;
    ///
    /// let connection = ConnectionConfig::new("redis://127.0.0.1:6379")
    ///     .connect_timeout(3.seconds())
    ///     .response_timeout(10.seconds());
    /// ```
    #[must_use]
    pub fn response_timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.response_timeout = Some(crate::clock::exact_duration(timeout).into());

        self
    }
}

/// What a Redis connection connects to: one server, or a cluster.
///
/// ```
/// use laravel::config::redis::{ConnectionConfig, Source};
///
/// let mut connection = ConnectionConfig::new("redis://127.0.0.1:6379");
/// connection.source = Source::Url("rediss://app:secret@redis.internal:6380".into());
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub enum Source {
    /// One server's URL, including any credentials.
    Url(String),
    /// The URLs of some of a cluster's nodes. The client discovers the rest of the cluster from
    /// these nodes.
    Cluster(Vec<String>),
}

impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let variant = match self {
            Self::Url(_) => "Url",
            Self::Cluster(_) => "Cluster",
        };

        write!(f, "{variant}([redacted])")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(config: &ConnectionConfig) -> &str {
        match &config.source {
            Source::Url(url) => url,
            Source::Cluster(_) => panic!("expected a URL source"),
        }
    }

    #[test]
    fn defaults_to_local_default_and_cache_databases() {
        let redis = Redis::from_env(&Env::default());

        assert_eq!(redis.default, "default");
        assert_eq!(url(&redis.connections["default"]), "redis://127.0.0.1:6379");
        assert_eq!(redis.connections["default"].database, Some(0));
        assert_eq!(url(&redis.connections["cache"]), "redis://127.0.0.1:6379");
        assert_eq!(redis.connections["cache"].database, Some(1));
    }

    #[test]
    fn reads_the_url_and_databases_from_the_environment() {
        let env = Env::from_iter([
            ("REDIS_URL", "redis://redis.internal:6380"),
            ("REDIS_DB", "3"),
            ("REDIS_CACHE_DB", "4"),
        ]);
        let redis = Redis::from_env(&env);

        assert_eq!(url(&redis.connections["default"]), "redis://redis.internal:6380");
        assert_eq!(redis.connections["default"].database, Some(3));
        assert_eq!(url(&redis.connections["cache"]), "redis://redis.internal:6380");
        assert_eq!(redis.connections["cache"].database, Some(4));
        assert!(env.validate().is_ok());
    }

    #[test]
    fn a_database_in_the_url_applies_to_both_connections() {
        let env = Env::from_iter([
            ("REDIS_URL", "rediss://app:secret@redis.internal:6379/3"),
            ("REDIS_DB", "4"),
            ("REDIS_CACHE_DB", "5"),
        ]);
        let redis = Redis::from_env(&env);

        assert_eq!(redis.connections["default"].database, None);
        assert_eq!(redis.connections["cache"].database, None);

        let socket = Redis::from_env(&Env::from_iter([("REDIS_URL", "redis+unix:///run/redis.sock?db=2")]));
        assert_eq!(socket.connections["cache"].database, None);

        let without = Redis::from_env(&Env::from_iter([("REDIS_URL", "redis://redis.internal:6379/")]));
        assert_eq!(without.connections["cache"].database, Some(1));
    }

    #[test]
    fn debug_output_redacts_credentials() {
        let config = ConnectionConfig::new("redis://app:secret@redis.internal:6379");
        let cluster = ConnectionConfig::cluster(["redis://app:secret@10.0.0.1:6379"]);

        assert!(!format!("{config:?}").contains("secret"));
        assert!(!format!("{cluster:?}").contains("secret"));
    }
}
