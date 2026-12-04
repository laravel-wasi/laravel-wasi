//! The adapter for Spin's WIT interfaces (`fermyon:spin@2.0.0`), which both Spin and the
//! laravel-wasi host implement.
//!
//! | Capability | Backed by |
//! |---|---|
//! | [`Sql`] | `fermyon:spin/sqlite` |
//! | [`Kv`] | `fermyon:spin/key-value` |
//! | [`Variables`] | `fermyon:spin/variables` |
//! | [`Clock`], [`Random`] | `wasi:clocks`, `wasi:random` |
//! | [`Blob`] | `laravel-wasi:blob/store` with the `host-blob` feature, which only the laravel-wasi host implements; without it every disk is [`BlobError::NoSuchBucket`] |
//! | [`OutboundHttp`] | nothing yet: every request is [`HttpError::Transport`] until the HTTP client lands |
//!
//! # What Spin's SQLite interface changes
//!
//! The interface reports neither the rows a statement changed nor the last row id, so after a
//! statement that returns no columns the adapter asks SQLite for both. They are right after an
//! `INSERT`, `UPDATE` or `DELETE`; after any other statement, such as `CREATE TABLE`, they are
//! still those of the last one that changed rows, and a statement with `RETURNING` reports none.

use std::sync::Arc;

use async_trait::async_trait;

use crate::system::{SystemClock, SystemRandom};
use crate::{
    Blob, BlobError, Clock, HttpError, HttpRequest, HttpResponse, Kv, KvError, OutboundHttp, Platform, Random, Sql,
    SqlError, SqlQueryResult, SqlRow, SqlStatement, SqlValue, Variables, VariablesError,
};
#[cfg(feature = "host-blob")]
use crate::{BlobMetadata, BlobObject};

#[allow(clippy::all, clippy::pedantic, clippy::nursery, missing_docs, unreachable_pub)]
mod bindings {
    wit_bindgen::generate!({
        inline: "
            package laravel-wasi:platform-spin;

            world imports {
                import fermyon:spin/sqlite@2.0.0;
                import fermyon:spin/key-value@2.0.0;
                import fermyon:spin/variables@2.0.0;
            }
        ",
        path: "../../wit/deps/spin@2.0.0",
        generate_all,
    });
}

use bindings::fermyon::spin::{key_value, sqlite, variables};

/// `laravel-wasi:blob`, imported only with `host-blob`: a component importing it starts on the
/// laravel-wasi host alone.
#[cfg(feature = "host-blob")]
#[allow(clippy::all, clippy::pedantic, clippy::nursery, missing_docs, unreachable_pub)]
mod blob_bindings {
    wit_bindgen::generate!({
        inline: "
            package laravel-wasi:platform-blob;

            world imports {
                import laravel-wasi:blob/store@0.1.0;
            }
        ",
        path: "../../wit/deps/blob@0.1.0",
        generate_all,
    });
}

#[cfg(feature = "host-blob")]
use blob_bindings::laravel_wasi::blob::store;

/// The capabilities of a `wasm32-wasip2` component whose host implements Spin's interfaces.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpinPlatform;

impl SpinPlatform {
    /// The platform of the running component.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl Platform for SpinPlatform {
    fn sql(&self, name: &str) -> Result<Arc<dyn Sql>, SqlError> {
        let connection = sqlite::Connection::open(name).map_err(|error| sql_error(name, error))?;
        Ok(Arc::new(SpinSql {
            name: name.to_owned(),
            connection,
        }))
    }

    fn kv(&self, label: &str) -> Result<Arc<dyn Kv>, KvError> {
        let store = key_value::Store::open(label).map_err(|error| kv_error(label, error))?;
        Ok(Arc::new(SpinKv {
            label: label.to_owned(),
            store,
        }))
    }

    #[cfg(feature = "host-blob")]
    fn blob(&self, disk: &str) -> Result<Arc<dyn Blob>, BlobError> {
        let store = store::Disk::open(disk).map_err(|error| blob_error(disk, error))?;
        Ok(Arc::new(HostBlob {
            disk: disk.to_owned(),
            store,
        }))
    }

    #[cfg(not(feature = "host-blob"))]
    fn blob(&self, disk: &str) -> Result<Arc<dyn Blob>, BlobError> {
        Err(BlobError::NoSuchBucket(disk.to_owned()))
    }

    fn variables(&self) -> Arc<dyn Variables> {
        Arc::new(SpinVariables)
    }

    fn http(&self) -> Arc<dyn OutboundHttp> {
        Arc::new(NoOutboundHttp)
    }

    fn clock(&self) -> Arc<dyn Clock> {
        Arc::new(SystemClock)
    }

    fn random(&self) -> Arc<dyn Random> {
        Arc::new(SystemRandom)
    }
}

/// A `fermyon:spin/sqlite` connection.
struct SpinSql {
    name: String,
    connection: sqlite::Connection,
}

impl std::fmt::Debug for SpinSql {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SpinSql").field("name", &self.name).finish()
    }
}

impl SpinSql {
    fn run(&self, statement: &str, params: &[SqlValue]) -> Result<SqlQueryResult, SqlError> {
        let params: Vec<sqlite::Value> = params.iter().map(to_wit).collect();
        let result = self
            .connection
            .execute(statement, &params)
            .map_err(|error| sql_error(&self.name, error))?;
        let mut result = SqlQueryResult {
            columns: result.columns,
            rows: result
                .rows
                .into_iter()
                .map(|row| SqlRow {
                    values: row.values.into_iter().map(from_wit).collect(),
                })
                .collect(),
            rows_affected: 0,
            last_insert_rowid: None,
        };

        // The interface reports neither, so a statement that returned no columns asks the
        // connection, which is the one that just ran it. SQLite keeps both from the last write,
        // so a statement that writes no rows, such as `CREATE TABLE`, reports the one before it.
        if result.columns.is_empty() {
            let counts = self
                .connection
                .execute("SELECT changes(), last_insert_rowid()", &[])
                .map_err(|error| sql_error(&self.name, error))?;
            if let Some([sqlite::Value::Integer(changes), sqlite::Value::Integer(rowid)]) =
                counts.rows.first().map(|row| row.values.as_slice())
            {
                result.rows_affected = u64::try_from(*changes).unwrap_or(0);
                result.last_insert_rowid = Some(*rowid);
            }
        }
        Ok(result)
    }

    fn control(&self, statement: &str) -> Result<(), SqlError> {
        self.connection
            .execute(statement, &[])
            .map(drop)
            .map_err(|error| sql_error(&self.name, error))
    }
}

#[async_trait]
impl Sql for SpinSql {
    async fn execute(&self, statement: &str, params: &[SqlValue]) -> Result<SqlQueryResult, SqlError> {
        self.run(statement, params)
    }

    async fn batch(&self, statements: &[SqlStatement]) -> Result<Vec<SqlQueryResult>, SqlError> {
        self.control("BEGIN IMMEDIATE")?;
        let results: Result<Vec<_>, _> = statements
            .iter()
            .map(|statement| self.run(&statement.sql, &statement.params))
            .collect();
        match results {
            Ok(results) => match self.control("COMMIT") {
                Ok(()) => Ok(results),
                Err(error) => {
                    // A commit that fails can leave the transaction open on the connection.
                    let _ = self.control("ROLLBACK");
                    Err(error)
                }
            },
            Err(error) => {
                // The first error is the one to report, whether or not the rollback succeeds.
                let _ = self.control("ROLLBACK");
                Err(error)
            }
        }
    }
}

fn to_wit(value: &SqlValue) -> sqlite::Value {
    match value {
        SqlValue::Null => sqlite::Value::Null,
        SqlValue::Integer(integer) => sqlite::Value::Integer(*integer),
        SqlValue::Real(real) => sqlite::Value::Real(*real),
        SqlValue::Text(text) => sqlite::Value::Text(text.clone()),
        SqlValue::Blob(bytes) => sqlite::Value::Blob(bytes.clone()),
    }
}

fn from_wit(value: sqlite::Value) -> SqlValue {
    match value {
        sqlite::Value::Null => SqlValue::Null,
        sqlite::Value::Integer(integer) => SqlValue::Integer(integer),
        sqlite::Value::Real(real) => SqlValue::Real(real),
        sqlite::Value::Text(text) => SqlValue::Text(text),
        sqlite::Value::Blob(bytes) => SqlValue::Blob(bytes),
    }
}

fn sql_error(name: &str, error: sqlite::Error) -> SqlError {
    match error {
        sqlite::Error::NoSuchDatabase => SqlError::NoSuchDatabase(name.to_owned()),
        sqlite::Error::AccessDenied => SqlError::AccessDenied(name.to_owned()),
        sqlite::Error::InvalidConnection => SqlError::Io("the connection is no longer valid".to_owned()),
        sqlite::Error::DatabaseFull => SqlError::Io("the database is full".to_owned()),
        // Spin reports a statement SQLite refused, and a failed read or write, the same way.
        sqlite::Error::Io(message) => SqlError::Query(message),
    }
}

/// A `laravel-wasi:blob/store` disk.
#[cfg(feature = "host-blob")]
struct HostBlob {
    disk: String,
    store: store::Disk,
}

#[cfg(feature = "host-blob")]
impl std::fmt::Debug for HostBlob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("HostBlob").field("disk", &self.disk).finish()
    }
}

#[cfg(feature = "host-blob")]
fn blob_error(disk: &str, error: store::Error) -> BlobError {
    match error {
        store::Error::NoSuchDisk => BlobError::NoSuchBucket(disk.to_owned()),
        store::Error::AccessDenied => BlobError::AccessDenied(disk.to_owned()),
        store::Error::InvalidKey(reason) => BlobError::Io(format!("disk `{disk}`: invalid key {reason}")),
        store::Error::Deadline => BlobError::Io(format!("disk `{disk}`: the request's deadline passed")),
        store::Error::Other(reason) => BlobError::Io(format!("disk `{disk}`: {reason}")),
    }
}

#[cfg(feature = "host-blob")]
fn blob_metadata(metadata: store::Metadata) -> BlobMetadata {
    BlobMetadata {
        key: metadata.key,
        size: metadata.size,
        content_type: metadata.content_type,
        etag: metadata.etag,
    }
}

#[cfg(feature = "host-blob")]
#[async_trait]
impl Blob for HostBlob {
    async fn get(&self, key: &str) -> Result<Option<BlobObject>, BlobError> {
        let object = self.store.get(key).map_err(|error| blob_error(&self.disk, error))?;
        Ok(object.map(|object| BlobObject {
            metadata: blob_metadata(object.metadata),
            bytes: object.bytes,
        }))
    }

    async fn put(&self, key: &str, data: Vec<u8>, content_type: Option<String>) -> Result<BlobMetadata, BlobError> {
        self.store
            .put(key, &data, content_type.as_deref())
            .map(blob_metadata)
            .map_err(|error| blob_error(&self.disk, error))
    }

    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        self.store.delete(key).map_err(|error| blob_error(&self.disk, error))
    }

    async fn head(&self, key: &str) -> Result<Option<BlobMetadata>, BlobError> {
        self.store
            .head(key)
            .map(|metadata| metadata.map(blob_metadata))
            .map_err(|error| blob_error(&self.disk, error))
    }

    async fn list(&self, prefix: Option<&str>) -> Result<Vec<BlobMetadata>, BlobError> {
        self.store
            .list(prefix)
            .map(|list| list.into_iter().map(blob_metadata).collect())
            .map_err(|error| blob_error(&self.disk, error))
    }
}

/// A `fermyon:spin/key-value` store.
struct SpinKv {
    label: String,
    store: key_value::Store,
}

impl std::fmt::Debug for SpinKv {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SpinKv").field("label", &self.label).finish()
    }
}

#[async_trait]
impl Kv for SpinKv {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, KvError> {
        self.store.get(key).map_err(|error| kv_error(&self.label, error))
    }

    async fn set(&self, key: &str, value: &[u8]) -> Result<(), KvError> {
        self.store.set(key, value).map_err(|error| kv_error(&self.label, error))
    }

    async fn delete(&self, key: &str) -> Result<(), KvError> {
        self.store.delete(key).map_err(|error| kv_error(&self.label, error))
    }

    async fn exists(&self, key: &str) -> Result<bool, KvError> {
        self.store.exists(key).map_err(|error| kv_error(&self.label, error))
    }

    async fn keys(&self, prefix: Option<&str>) -> Result<Vec<String>, KvError> {
        let mut keys = self.store.get_keys().map_err(|error| kv_error(&self.label, error))?;
        if let Some(prefix) = prefix {
            keys.retain(|key| key.starts_with(prefix));
        }
        keys.sort_unstable();
        Ok(keys)
    }
}

fn kv_error(label: &str, error: key_value::Error) -> KvError {
    match error {
        key_value::Error::NoSuchStore => KvError::NoSuchStore(label.to_owned()),
        key_value::Error::AccessDenied => KvError::AccessDenied(label.to_owned()),
        key_value::Error::StoreTableFull => KvError::Other("too many stores are open".to_owned()),
        key_value::Error::Other(message) => KvError::Other(message),
    }
}

/// `fermyon:spin/variables`. Spin names variables in lower case, so `APP_KEY` reads `app_key`.
#[derive(Clone, Copy, Debug)]
struct SpinVariables;

impl Variables for SpinVariables {
    fn get(&self, name: &str) -> Result<Option<String>, VariablesError> {
        match variables::get(&name.to_ascii_lowercase()) {
            Ok(value) => Ok(Some(value)),
            Err(variables::Error::Undefined(_)) => Ok(None),
            Err(variables::Error::InvalidName(message)) => Err(VariablesError::InvalidName(message)),
            Err(variables::Error::Provider(message) | variables::Error::Other(message)) => {
                Err(VariablesError::Provider(message))
            }
        }
    }
}

/// Outbound HTTP on WASI goes over Tokio sockets, which the HTTP client provides.
#[derive(Clone, Copy, Debug)]
struct NoOutboundHttp;

#[async_trait]
impl OutboundHttp for NoOutboundHttp {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Transport(
            "the Spin adapter has no outbound HTTP client yet".to_owned(),
        ))
    }
}
