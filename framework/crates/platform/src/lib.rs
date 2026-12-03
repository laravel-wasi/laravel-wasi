//! Platform capability traits and in-memory fakes for `laravel-wasi`.
//!
//! This crate freezes the host/guest capability boundary (Wave 0, task W0-4) so Track A4
//! (Spin/Workers adapters), Track C2 (`sqlx-wasi`), Track D (cache, storage, HTTP client),
//! and Track E3 (Wasmtime host providers) can build in parallel without conflicts.

pub mod fake;

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use thiserror::Error;

// ---------------------------------------------------------------------------
// Sql
// ---------------------------------------------------------------------------

/// A single bound parameter or column value in a SQL query.
#[derive(Clone, Debug, PartialEq)]
pub enum SqlValue {
    /// SQL `NULL`.
    Null,
    /// 64-bit signed integer.
    Integer(i64),
    /// 64-bit floating-point number.
    Real(f64),
    /// UTF-8 string.
    Text(String),
    /// Raw byte sequence.
    Blob(Vec<u8>),
}

/// A single row returned from a SQL query.
#[derive(Clone, Debug, PartialEq)]
pub struct SqlRow {
    /// Column values in the same order as [`SqlQueryResult::columns`].
    pub values: Vec<SqlValue>,
}

/// The result of executing a single SQL statement.
#[derive(Clone, Debug, PartialEq)]
pub struct SqlQueryResult {
    /// Column names for result rows.
    pub columns: Vec<String>,
    /// Returned rows.
    pub rows: Vec<SqlRow>,
    /// Number of rows affected by an `INSERT`, `UPDATE`, or `DELETE`.
    pub rows_affected: u64,
    /// Last inserted row ID, if reported by the backend.
    pub last_insert_rowid: Option<i64>,
}

impl SqlQueryResult {
    /// Creates an empty result with no rows and zero affected rows.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            columns: Vec::new(),
            rows: Vec::new(),
            rows_affected: 0,
            last_insert_rowid: None,
        }
    }
}

/// A parameterized SQL statement for batch execution.
#[derive(Clone, Debug, PartialEq)]
pub struct SqlStatement {
    /// SQL text with backend-appropriate placeholders.
    pub sql: String,
    /// Positional parameter bindings.
    pub params: Vec<SqlValue>,
}

/// Errors produced by a [`Sql`] capability provider.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum SqlError {
    /// The requested named database does not exist.
    #[error("no such database: {0}")]
    NoSuchDatabase(String),
    /// The guest is not permitted to access the requested database.
    #[error("access denied to database: {0}")]
    AccessDenied(String),
    /// The statement or parameter binding failed on the database engine.
    #[error("query failed: {0}")]
    Query(String),
    /// The backend does not support the requested operation (e.g. interactive transactions on D1).
    #[error("unsupported SQL operation: {0}")]
    Unsupported(String),
    /// Transport or I/O failure.
    #[error("SQL I/O error: {0}")]
    Io(String),
}

/// Host SQL capability used by `sqlx-wasi` (SQLite/D1) and host-backed SQL transports.
#[async_trait]
pub trait Sql: Send + Sync + std::fmt::Debug {
    /// Executes a single parameterized SQL statement.
    async fn execute(&self, statement: &str, params: &[SqlValue]) -> Result<SqlQueryResult, SqlError>;

    /// Executes a sequence of statements atomically as a batch where supported.
    async fn batch(&self, statements: &[SqlStatement]) -> Result<Vec<SqlQueryResult>, SqlError> {
        let mut results = Vec::with_capacity(statements.len());
        for stmt in statements {
            results.push(self.execute(&stmt.sql, &stmt.params).await?);
        }
        Ok(results)
    }
}

// ---------------------------------------------------------------------------
// Kv
// ---------------------------------------------------------------------------

/// Errors produced by a [`Kv`] capability provider.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum KvError {
    /// The requested named store does not exist.
    #[error("no such key-value store: {0}")]
    NoSuchStore(String),
    /// The guest is not permitted to access this store.
    #[error("access denied to key-value store: {0}")]
    AccessDenied(String),
    /// Stored value is not a valid integer for atomic increment.
    #[error("value for key `{0}` is not an integer")]
    NotAnInteger(String),
    /// Transport or backend failure.
    #[error("key-value error: {0}")]
    Other(String),
}

/// Host key-value capability (Spin `key-value`, Cloudflare KV, host KV).
#[async_trait]
pub trait Kv: Send + Sync + std::fmt::Debug {
    /// Fetches the raw value stored at `key`, or `None` if missing or expired.
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, KvError>;

    /// Writes `value` at `key` with an optional time-to-live.
    async fn set(&self, key: &str, value: &[u8], ttl: Option<Duration>) -> Result<(), KvError>;

    /// Deletes `key`. Deleting a missing key succeeds.
    async fn delete(&self, key: &str) -> Result<(), KvError>;

    /// Returns `true` if `key` currently exists and is not expired.
    async fn exists(&self, key: &str) -> Result<bool, KvError> {
        Ok(self.get(key).await?.is_some())
    }

    /// Lists keys, optionally filtered by `prefix`.
    async fn keys(&self, prefix: Option<&str>) -> Result<Vec<String>, KvError>;

    /// Atomically adds `delta` to an integer counter stored at `key`, initializing it to `0` if absent.
    async fn increment(&self, key: &str, delta: i64) -> Result<i64, KvError>;
}

// ---------------------------------------------------------------------------
// Blob
// ---------------------------------------------------------------------------

/// Metadata for a stored blob object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobMetadata {
    /// Object key/path within the bucket or disk.
    pub key: String,
    /// Size of the object in bytes.
    pub size: u64,
    /// Optional MIME content type.
    pub content_type: Option<String>,
    /// Optional entity tag / version hash.
    pub etag: Option<String>,
}

/// A blob object with its bytes and metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobObject {
    /// Object metadata.
    pub metadata: BlobMetadata,
    /// Raw object contents.
    pub bytes: Vec<u8>,
}

/// Errors produced by a [`Blob`] capability provider.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum BlobError {
    /// The requested bucket/disk does not exist.
    #[error("no such blob bucket: {0}")]
    NoSuchBucket(String),
    /// The guest is not permitted to access this bucket.
    #[error("access denied to blob bucket: {0}")]
    AccessDenied(String),
    /// Transport or I/O failure.
    #[error("blob error: {0}")]
    Io(String),
}

/// Host object/blob storage capability (host disk/S3, Cloudflare R2).
#[async_trait]
pub trait Blob: Send + Sync + std::fmt::Debug {
    /// Reads an object by `key`, returning `None` if it does not exist.
    async fn get(&self, key: &str) -> Result<Option<BlobObject>, BlobError>;

    /// Writes `data` at `key`, returning its updated metadata.
    async fn put(&self, key: &str, data: Vec<u8>, content_type: Option<String>) -> Result<BlobMetadata, BlobError>;

    /// Deletes an object by `key`. Deleting a missing key succeeds.
    async fn delete(&self, key: &str) -> Result<(), BlobError>;

    /// Fetches metadata for `key` without reading its body.
    async fn head(&self, key: &str) -> Result<Option<BlobMetadata>, BlobError>;

    /// Lists objects, optionally filtered by `prefix`.
    async fn list(&self, prefix: Option<&str>) -> Result<Vec<BlobMetadata>, BlobError>;
}

// ---------------------------------------------------------------------------
// Variables
// ---------------------------------------------------------------------------

/// Errors produced by a [`Variables`] capability provider.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum VariablesError {
    /// Variable name is syntactically invalid for the provider.
    #[error("invalid variable name: {0}")]
    InvalidName(String),
    /// Provider-specific failure.
    #[error("variables provider error: {0}")]
    Provider(String),
}

/// Host configuration/secret variables capability (env vars, Spin variables, Workers env bindings).
pub trait Variables: Send + Sync + std::fmt::Debug {
    /// Returns the value of `name`, or `None` if it is not defined.
    ///
    /// # Errors
    ///
    /// Returns [`VariablesError`] if the variable name is invalid or the provider fails.
    fn get(&self, name: &str) -> Result<Option<String>, VariablesError>;
}

// ---------------------------------------------------------------------------
// OutboundHttp
// ---------------------------------------------------------------------------

/// An outbound HTTP request sent through [`OutboundHttp`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    /// HTTP method (`GET`, `POST`, etc.).
    pub method: String,
    /// Full request URL including scheme and host.
    pub url: String,
    /// Request headers (lowercase or canonical names).
    pub headers: BTreeMap<String, String>,
    /// Request body bytes.
    pub body: Vec<u8>,
    /// Optional per-request timeout.
    pub timeout: Option<Duration>,
}

/// An outbound HTTP response returned by [`OutboundHttp`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code (e.g. 200).
    pub status: u16,
    /// Response headers.
    pub headers: BTreeMap<String, String>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

/// Errors produced by an [`OutboundHttp`] capability provider.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum HttpError {
    /// The target host is blocked by the outbound allow-list.
    #[error("outbound host denied: {0}")]
    HostDenied(String),
    /// The request timed out.
    #[error("outbound HTTP request timed out")]
    Timeout,
    /// Invalid URL or request structure.
    #[error("invalid HTTP request: {0}")]
    InvalidRequest(String),
    /// Network, TLS, or protocol failure.
    #[error("outbound HTTP error: {0}")]
    Transport(String),
}

/// Outbound HTTP client capability (hyper+rustls over Tokio sockets on WASI, `fetch` on Workers).
#[async_trait]
pub trait OutboundHttp: Send + Sync + std::fmt::Debug {
    /// Sends an outbound HTTP request and returns the full response.
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError>;
}

// ---------------------------------------------------------------------------
// Clock
// ---------------------------------------------------------------------------

/// Wall-clock and monotonic-clock capability.
pub trait Clock: Send + Sync + std::fmt::Debug {
    /// Current wall-clock time as milliseconds since the Unix epoch.
    fn now_unix_millis(&self) -> u64;

    /// Current wall-clock time as a [`SystemTime`].
    fn now_system_time(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(self.now_unix_millis())
    }

    /// Monotonically non-decreasing timestamp in milliseconds.
    fn monotonic_millis(&self) -> u64;
}

// ---------------------------------------------------------------------------
// Random
// ---------------------------------------------------------------------------

/// Errors produced by a [`Random`] capability provider.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum RandomError {
    /// The underlying entropy source failed.
    #[error("random source failed: {0}")]
    Unavailable(String),
}

/// Cryptographically secure randomness capability.
pub trait Random: Send + Sync + std::fmt::Debug {
    /// Fills `dest` with cryptographically secure random bytes.
    ///
    /// # Errors
    ///
    /// Returns [`RandomError`] if the underlying CSPRNG is unavailable.
    fn fill_bytes(&self, dest: &mut [u8]) -> Result<(), RandomError>;

    /// Allocates and returns `len` random bytes.
    ///
    /// # Errors
    ///
    /// Returns [`RandomError`] if the underlying CSPRNG is unavailable.
    fn bytes(&self, len: usize) -> Result<Vec<u8>, RandomError> {
        let mut buf = vec![0u8; len];
        self.fill_bytes(&mut buf)?;
        Ok(buf)
    }
}
