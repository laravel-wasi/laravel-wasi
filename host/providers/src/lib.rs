//! The providers behind Spin's interfaces (`fermyon:spin@2.0.0`) on the laravel-wasi host, so a
//! component that runs on Spin runs here unchanged.
//!
//! | Interface | Backed by |
//! |---|---|
//! | `fermyon:spin/sqlite` | A SQLite file per `[database.<name>]` with `driver = "sqlite"`. Each `open` is a new connection to it. |
//! | `fermyon:spin/key-value` | A SQLite file per `[kv.<label>]`, shared by every instance. |
//! | `fermyon:spin/variables` | The guest variables the host resolved, by their lowercased names. |
//! | `laravel-wasi:blob/store` | A directory or an S3 bucket per `[storage.disks.<name>]`. Spin has no such interface. |
//!
//! A name the host was not given is refused: `no-such-database`, `no-such-store`, `undefined` or
//! `no-such-disk`.
//!
//! A connection reaches only its own file: `ATTACH` of a file, `VACUUM INTO` and the pragmas that move
//! SQLite's files are refused. A call made while answering a request ends at the request's
//! deadline: it stops waiting for locks, a running statement is interrupted, and a commit not
//! decided by then rolls back.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::{Value as SqlValue, ValueRef};
use wasmtime::component::{HasData, Linker, Resource, ResourceTable};

mod blob;

#[allow(clippy::all, missing_docs, missing_debug_implementations)]
mod bindings {
    wasmtime::component::bindgen!({
        inline: "
            package laravel-wasi:host-providers;

            world spin-providers {
                import fermyon:spin/sqlite@2.0.0;
                import fermyon:spin/key-value@2.0.0;
                import fermyon:spin/variables@2.0.0;
                import laravel-wasi:blob/store@0.1.0;
            }
        ",
        path: ["../../wit/deps/spin@2.0.0", "../../wit/deps/blob@0.1.0"],
        imports: { default: async | trappable },
        with: {
            "fermyon:spin/sqlite.connection": super::SqliteConnection,
            "fermyon:spin/key-value.store": super::KvStore,
            "laravel-wasi:blob/store.disk": super::BlobDisk,
        },
    });
}

use bindings::fermyon::spin::{key_value, sqlite, variables};
use bindings::laravel_wasi::blob::store;

/// How long a statement waits for another connection's write to finish.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// What the host was given to provide, shared by every instance.
#[derive(Clone, Default)]
pub struct Providers {
    sqlite: BTreeMap<String, PathBuf>,
    kv: BTreeMap<String, Arc<Mutex<rusqlite::Connection>>>,
    variables: BTreeMap<String, String>,
    disks: BTreeMap<String, blob::Disk>,
}

/// How the host reaches an S3 bucket.
#[derive(Clone, Default)]
pub struct S3Config {
    /// The bucket.
    pub bucket: String,
    /// The bucket's region; `us-east-1` when only an endpoint is given.
    pub region: Option<String>,
    /// An S3-compatible endpoint, such as MinIO's, instead of AWS.
    pub endpoint: Option<String>,
    /// Addresses the bucket in the path, not the host name.
    pub path_style: bool,
    /// The access key id.
    pub access_key: String,
    /// The secret access key.
    pub secret_key: String,
    /// A session token, for temporary credentials.
    pub session_token: Option<String>,
    /// How the endpoint treats `If-Match` on deletes.
    pub conditional_delete: ConditionalDelete,
}

/// How an S3 disk deletes an object only if it is still the version a guest was shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConditionalDelete {
    /// Found out on the first conditional delete, by a probe object under `.laravel-wasi/`. An
    /// endpoint found to ignore `If-Match` refuses conditional deletes.
    #[default]
    Probe,
    /// The endpoint enforces `If-Match` on deletes.
    Enforced,
    /// The endpoint ignores it: a `head` comes before an unconditional delete, so a write landing
    /// between the two is lost.
    BestEffort,
}

impl std::fmt::Debug for S3Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Config")
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("endpoint", &self.endpoint)
            .field("path_style", &self.path_style)
            .field("conditional_delete", &self.conditional_delete)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Providers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Providers")
            .field("sqlite", &self.sqlite)
            .field("kv", &self.kv.keys().collect::<Vec<_>>())
            .field("variables", &self.variables.keys().collect::<Vec<_>>())
            .field("disks", &self.disks)
            .finish()
    }
}

/// A provider that could not be set up.
#[derive(Debug)]
pub struct ProviderError {
    /// What was being set up.
    pub what: String,
    /// Why it failed.
    pub reason: String,
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.what, self.reason)
    }
}

impl std::error::Error for ProviderError {}

impl Providers {
    /// Serves the SQLite database `name` from the file at `path`, creating it and its directory.
    ///
    /// # Errors
    ///
    /// If the file cannot be created or opened as a SQLite database.
    pub fn sqlite(&mut self, name: &str, path: impl AsRef<Path>) -> Result<(), ProviderError> {
        let path = path.as_ref();
        let failed = |reason: String| ProviderError {
            what: format!("SQLite database `{name}` at `{}`", path.display()),
            reason,
        };
        connect(path).map_err(failed)?;
        self.sqlite.insert(name.to_owned(), path.to_owned());
        Ok(())
    }

    /// Serves the key-value store `label` from the SQLite file at `path`, creating it and its
    /// directory.
    ///
    /// # Errors
    ///
    /// If the file cannot be created or opened as a SQLite database.
    pub fn kv(&mut self, label: &str, path: impl AsRef<Path>) -> Result<(), ProviderError> {
        let path = path.as_ref();
        let failed = |reason: String| ProviderError {
            what: format!("key-value store `{label}` at `{}`", path.display()),
            reason,
        };
        let connection = connect(path).map_err(failed)?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS spin_key_value (key TEXT PRIMARY KEY, value BLOB NOT NULL)",
            )
            .map_err(|error| failed(error.to_string()))?;
        self.kv
            .insert(label.to_owned(), Arc::new(Mutex::new(connection)));
        Ok(())
    }

    /// Serves the variable `name`, which the guest reads by its lowercased name.
    pub fn variable(&mut self, name: &str, value: impl Into<String>) {
        self.variables
            .insert(name.to_ascii_lowercase(), value.into());
    }

    /// Serves the disk `name` from the directory `root`, creating it.
    ///
    /// # Errors
    ///
    /// If the directory cannot be created.
    pub fn directory_disk(
        &mut self,
        name: &str,
        root: impl AsRef<Path>,
    ) -> Result<(), ProviderError> {
        let root = root.as_ref();
        let failed = |reason: String| ProviderError {
            what: format!("disk `{name}` at `{}`", root.display()),
            reason,
        };
        if root.as_os_str().is_empty() {
            return Err(failed("give the disk a directory".to_owned()));
        }
        std::fs::create_dir_all(root).map_err(|error| failed(error.to_string()))?;
        let root = root
            .canonicalize()
            .map_err(|error| failed(error.to_string()))?;
        self.disks
            .insert(name.to_owned(), blob::Disk::Directory(Arc::new(root)));
        Ok(())
    }

    /// Serves the disk `name` from an S3 bucket. Nothing is sent until the guest uses it.
    pub fn s3_disk(&mut self, name: &str, config: S3Config) {
        let credentials = aws_sdk_s3::config::Credentials::new(
            config.access_key,
            config.secret_key,
            config.session_token,
            None,
            "laravel.toml",
        );
        let region = config.region.unwrap_or_else(|| "us-east-1".to_owned());
        let mut builder = aws_sdk_s3::config::Builder::new()
            .behavior_version(aws_sdk_s3::config::BehaviorVersion::latest())
            .http_client(
                aws_smithy_http_client::Builder::new()
                    .tls_provider(aws_smithy_http_client::tls::Provider::Rustls(
                        aws_smithy_http_client::tls::rustls_provider::CryptoMode::Ring,
                    ))
                    .build_https(),
            )
            .region(aws_sdk_s3::config::Region::new(region.clone()))
            .credentials_provider(credentials)
            .force_path_style(config.path_style);
        let endpoint_url = config.endpoint;
        if let Some(endpoint) = &endpoint_url {
            builder = builder.endpoint_url(endpoint);
        }
        if config.conditional_delete == ConditionalDelete::BestEffort {
            tracing::warn!(
                disk = name,
                "conditional deletes on this S3 disk are best-effort: a move can delete a write that \
                 replaced its source while it ran"
            );
        }
        let s3 = blob::S3 {
            disk: name.to_owned(),
            bucket: config.bucket,
            region,
            endpoint: endpoint_url,
            conditional_delete: config.conditional_delete,
            honours_if_match: tokio::sync::OnceCell::new(),
            client: aws_sdk_s3::Client::from_conf(builder.build()),
        };
        self.disks
            .insert(name.to_owned(), blob::Disk::S3(Arc::new(s3)));
    }
}

fn connect(path: &Path) -> Result<rusqlite::Connection, String> {
    if path.as_os_str().is_empty() {
        return Err("an empty path is a private temporary database; give a file".to_owned());
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let connection = rusqlite::Connection::open(path).map_err(|error| error.to_string())?;
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .and_then(|()| connection.pragma_update(None, "journal_mode", "WAL"))
        .and_then(|_| {
            connection.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        })
        .map_err(|error| error.to_string())?;
    connection.authorizer(Some(confine));
    Ok(connection)
}

/// Keeps a connection to its own file. `VACUUM INTO` is refused too, as it attaches its target.
fn confine(context: AuthContext<'_>) -> Authorization {
    match context.action {
        // `VACUUM` attaches a private temporary database, named "".
        AuthAction::Attach { filename: "" } => Authorization::Allow,
        AuthAction::Attach { .. } => Authorization::Deny,
        // A file name that is an expression, not a literal, reaches the authorizer as no name.
        AuthAction::Unknown {
            code: rusqlite::ffi::SQLITE_ATTACH,
            ..
        } => Authorization::Deny,
        AuthAction::Pragma { pragma_name, .. }
            if ["temp_store_directory", "data_store_directory"]
                .iter()
                .any(|name| pragma_name.eq_ignore_ascii_case(name)) =>
        {
            Authorization::Deny
        }
        _ => Authorization::Allow,
    }
}

fn expired() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
        Some("the request's deadline passed".to_owned()),
    )
}

/// Runs `work` on `connection` by `deadline`: lock waits end there, a statement still running is
/// interrupted, and a commit decided after it rolls back.
fn within<R>(
    connection: &rusqlite::Connection,
    deadline: Option<Instant>,
    work: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<R>,
) -> rusqlite::Result<R> {
    let Some(deadline) = deadline else {
        connection.busy_timeout(BUSY_TIMEOUT)?;
        connection.progress_handler(0, None::<fn() -> bool>);
        connection.commit_hook(None::<fn() -> bool>);
        return work(connection);
    };
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(abandon(connection));
    }
    // SQLite waits for a lock in whole milliseconds, rounded down: one more keeps it waiting until
    // the deadline has passed, not just before it.
    connection.busy_timeout((left + Duration::from_millis(1)).min(BUSY_TIMEOUT))?;
    connection.progress_handler(1_000, Some(move || Instant::now() >= deadline));
    connection.commit_hook(Some(move || Instant::now() >= deadline));
    match work(connection) {
        Err(_) if Instant::now() >= deadline => Err(abandon(connection)),
        result => result,
    }
}

/// Rolls back what `connection` had begun when its deadline passed.
fn abandon(connection: &rusqlite::Connection) -> rusqlite::Error {
    connection.progress_handler(0, None::<fn() -> bool>);
    connection.commit_hook(None::<fn() -> bool>);
    if !connection.is_autocommit() {
        let _ = connection.execute_batch("ROLLBACK");
    }
    expired()
}

/// A guest's `fermyon:spin/sqlite` connection.
#[derive(Debug)]
pub struct SqliteConnection(Arc<Mutex<rusqlite::Connection>>);

/// A guest's `fermyon:spin/key-value` store.
#[derive(Debug)]
pub struct KvStore(Arc<Mutex<rusqlite::Connection>>);

/// A guest's `laravel-wasi:blob/store` disk.
#[derive(Debug)]
pub struct BlobDisk(blob::Disk);

/// What the providers need from a store's data.
#[derive(Debug)]
pub struct ProvidersCtx<'a> {
    /// The table the guest's resources live in.
    pub table: &'a mut ResourceTable,
    /// What is provided.
    pub providers: &'a Providers,
    /// When the request the guest is answering ends, if it is answering one.
    pub deadline: Option<Instant>,
}

struct HasProviders;

impl HasData for HasProviders {
    type Data<'a> = ProvidersCtx<'a>;
}

/// Adds the providers' interfaces to `linker`.
///
/// # Errors
///
/// If the linker already defines them.
pub fn add_to_linker<T: Send + 'static>(
    linker: &mut Linker<T>,
    get: fn(&mut T) -> ProvidersCtx<'_>,
) -> wasmtime::Result<()> {
    bindings::SpinProviders::add_to_linker::<T, HasProviders>(linker, get)
}

fn lock(connection: &Mutex<rusqlite::Connection>) -> MutexGuard<'_, rusqlite::Connection> {
    connection.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `work` on a blocking thread, so SQLite's file I/O and lock waits leave the runtime alone.
async fn blocking<R: Send + 'static, E>(
    work: impl FnOnce() -> Result<R, E> + Send + 'static,
    lost: impl FnOnce(String) -> E,
) -> Result<R, E>
where
    E: Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(error) => Err(lost(error.to_string())),
    }
}

fn sql_error(error: &rusqlite::Error) -> sqlite::Error {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DiskFull) => sqlite::Error::DatabaseFull,
        _ => sqlite::Error::Io(error.to_string()),
    }
}

fn kv_error(error: &rusqlite::Error) -> key_value::Error {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DiskFull) => key_value::Error::StoreTableFull,
        _ => key_value::Error::Other(error.to_string()),
    }
}

fn run(
    connection: &rusqlite::Connection,
    statement: &str,
    parameters: Vec<sqlite::Value>,
) -> rusqlite::Result<sqlite::QueryResult> {
    let mut prepared = connection.prepare(statement)?;
    let columns: Vec<String> = prepared
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let parameters = parameters.into_iter().map(|value| match value {
        sqlite::Value::Integer(value) => SqlValue::Integer(value),
        sqlite::Value::Real(value) => SqlValue::Real(value),
        sqlite::Value::Text(value) => SqlValue::Text(value),
        sqlite::Value::Blob(value) => SqlValue::Blob(value),
        sqlite::Value::Null => SqlValue::Null,
    });
    let mut rows = prepared.query(rusqlite::params_from_iter(parameters))?;
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        let mut values = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            values.push(match row.get_ref(index)? {
                ValueRef::Integer(value) => sqlite::Value::Integer(value),
                ValueRef::Real(value) => sqlite::Value::Real(value),
                ValueRef::Text(value) => {
                    sqlite::Value::Text(String::from_utf8_lossy(value).into_owned())
                }
                ValueRef::Blob(value) => sqlite::Value::Blob(value.to_vec()),
                ValueRef::Null => sqlite::Value::Null,
            });
        }
        results.push(sqlite::RowResult { values });
    }
    Ok(sqlite::QueryResult {
        columns,
        rows: results,
    })
}

impl sqlite::Host for ProvidersCtx<'_> {}

impl sqlite::HostConnection for ProvidersCtx<'_> {
    async fn open(
        &mut self,
        database: String,
    ) -> wasmtime::Result<Result<Resource<SqliteConnection>, sqlite::Error>> {
        let Some(path) = self.providers.sqlite.get(&database).cloned() else {
            return Ok(Err(sqlite::Error::NoSuchDatabase));
        };
        let opened = blocking(
            move || connect(&path).map_err(sqlite::Error::Io),
            sqlite::Error::Io,
        )
        .await;
        match opened {
            Ok(connection) => Ok(Ok(self
                .table
                .push(SqliteConnection(Arc::new(Mutex::new(connection))))?)),
            Err(error) => Ok(Err(error)),
        }
    }

    async fn execute(
        &mut self,
        connection: Resource<SqliteConnection>,
        statement: String,
        parameters: Vec<sqlite::Value>,
    ) -> wasmtime::Result<Result<sqlite::QueryResult, sqlite::Error>> {
        let connection = Arc::clone(&self.table.get(&connection)?.0);
        let deadline = self.deadline;
        Ok(blocking(
            move || {
                within(&lock(&connection), deadline, |connection| {
                    run(connection, &statement, parameters)
                })
                .map_err(|e| sql_error(&e))
            },
            sqlite::Error::Io,
        )
        .await)
    }

    async fn drop(&mut self, connection: Resource<SqliteConnection>) -> wasmtime::Result<()> {
        self.table.delete(connection)?;
        Ok(())
    }
}

impl ProvidersCtx<'_> {
    async fn with_store<R: Send + 'static>(
        &mut self,
        store: &Resource<KvStore>,
        work: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<R> + Send + 'static,
    ) -> wasmtime::Result<Result<R, key_value::Error>> {
        let connection = Arc::clone(&self.table.get(store)?.0);
        let deadline = self.deadline;
        Ok(blocking(
            move || within(&lock(&connection), deadline, work).map_err(|e| kv_error(&e)),
            key_value::Error::Other,
        )
        .await)
    }
}

impl key_value::Host for ProvidersCtx<'_> {}

impl key_value::HostStore for ProvidersCtx<'_> {
    async fn open(
        &mut self,
        label: String,
    ) -> wasmtime::Result<Result<Resource<KvStore>, key_value::Error>> {
        let Some(connection) = self.providers.kv.get(&label) else {
            return Ok(Err(key_value::Error::NoSuchStore));
        };
        Ok(Ok(self.table.push(KvStore(Arc::clone(connection)))?))
    }

    async fn get(
        &mut self,
        store: Resource<KvStore>,
        key: String,
    ) -> wasmtime::Result<Result<Option<Vec<u8>>, key_value::Error>> {
        self.with_store(&store, move |connection| {
            let mut statement =
                connection.prepare_cached("SELECT value FROM spin_key_value WHERE key = ?1")?;
            let mut rows = statement.query([key])?;
            rows.next()?.map(|row| row.get(0)).transpose()
        })
        .await
    }

    async fn set(
        &mut self,
        store: Resource<KvStore>,
        key: String,
        value: Vec<u8>,
    ) -> wasmtime::Result<Result<(), key_value::Error>> {
        self.with_store(&store, move |connection| {
            connection
                .prepare_cached(
                    "INSERT INTO spin_key_value (key, value) VALUES (?1, ?2)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                )?
                .execute(rusqlite::params![key, value])
                .map(drop)
        })
        .await
    }

    async fn delete(
        &mut self,
        store: Resource<KvStore>,
        key: String,
    ) -> wasmtime::Result<Result<(), key_value::Error>> {
        self.with_store(&store, move |connection| {
            connection
                .prepare_cached("DELETE FROM spin_key_value WHERE key = ?1")?
                .execute([key])
                .map(drop)
        })
        .await
    }

    async fn exists(
        &mut self,
        store: Resource<KvStore>,
        key: String,
    ) -> wasmtime::Result<Result<bool, key_value::Error>> {
        self.with_store(&store, move |connection| {
            connection
                .prepare_cached("SELECT 1 FROM spin_key_value WHERE key = ?1")?
                .exists([key])
        })
        .await
    }

    async fn get_keys(
        &mut self,
        store: Resource<KvStore>,
    ) -> wasmtime::Result<Result<Vec<String>, key_value::Error>> {
        self.with_store(&store, |connection| {
            connection
                .prepare_cached("SELECT key FROM spin_key_value ORDER BY key")?
                .query_map([], |row| row.get(0))?
                .collect()
        })
        .await
    }

    async fn drop(&mut self, store: Resource<KvStore>) -> wasmtime::Result<()> {
        self.table.delete(store)?;
        Ok(())
    }
}

impl store::Host for ProvidersCtx<'_> {}

impl ProvidersCtx<'_> {
    fn disk(&self, disk: &Resource<BlobDisk>) -> wasmtime::Result<blob::Disk> {
        Ok(self.table.get(disk)?.0.clone())
    }
}

impl store::HostDisk for ProvidersCtx<'_> {
    async fn open(
        &mut self,
        name: String,
    ) -> wasmtime::Result<Result<Resource<BlobDisk>, store::Error>> {
        let Some(disk) = self.providers.disks.get(&name) else {
            return Ok(Err(store::Error::NoSuchDisk));
        };
        Ok(Ok(self.table.push(BlobDisk(disk.clone()))?))
    }

    async fn get(
        &mut self,
        disk: Resource<BlobDisk>,
        key: String,
    ) -> wasmtime::Result<Result<Option<store::Object>, store::Error>> {
        Ok(self.disk(&disk)?.get(key, self.deadline).await)
    }

    async fn head(
        &mut self,
        disk: Resource<BlobDisk>,
        key: String,
    ) -> wasmtime::Result<Result<Option<store::Metadata>, store::Error>> {
        Ok(self.disk(&disk)?.head(key, self.deadline).await)
    }

    async fn put(
        &mut self,
        disk: Resource<BlobDisk>,
        key: String,
        bytes: Vec<u8>,
        content_type: Option<String>,
    ) -> wasmtime::Result<Result<store::Metadata, store::Error>> {
        Ok(self
            .disk(&disk)?
            .put(key, bytes, content_type, self.deadline)
            .await)
    }

    async fn delete(
        &mut self,
        disk: Resource<BlobDisk>,
        key: String,
    ) -> wasmtime::Result<Result<(), store::Error>> {
        Ok(self.disk(&disk)?.delete(key, self.deadline).await)
    }

    async fn delete_if(
        &mut self,
        disk: Resource<BlobDisk>,
        key: String,
        etag: String,
    ) -> wasmtime::Result<Result<bool, store::Error>> {
        Ok(self.disk(&disk)?.delete_if(key, etag, self.deadline).await)
    }

    async fn same_object(
        &mut self,
        disk: Resource<BlobDisk>,
        key: String,
        other: Resource<BlobDisk>,
        other_key: String,
    ) -> wasmtime::Result<Result<bool, store::Error>> {
        let other = self.disk(&other)?;
        Ok(self
            .disk(&disk)?
            .same_object(key, &other, other_key, self.deadline)
            .await)
    }

    async fn list(
        &mut self,
        disk: Resource<BlobDisk>,
        prefix: Option<String>,
    ) -> wasmtime::Result<Result<Vec<store::Metadata>, store::Error>> {
        Ok(self.disk(&disk)?.list(prefix, self.deadline).await)
    }

    async fn drop(&mut self, disk: Resource<BlobDisk>) -> wasmtime::Result<()> {
        self.table.delete(disk)?;
        Ok(())
    }
}

impl variables::Host for ProvidersCtx<'_> {
    async fn get(&mut self, name: String) -> wasmtime::Result<Result<String, variables::Error>> {
        let valid = name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !valid {
            return Ok(Err(variables::Error::InvalidName(format!(
                "`{name}`: a variable name is lowercase letters, digits and `_`, and starts with a letter"
            ))));
        }
        Ok(self
            .providers
            .variables
            .get(&name)
            .cloned()
            .ok_or(variables::Error::Undefined(name)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "laravel-wasi-providers-{test}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_connection_reaches_only_its_own_file() {
        let dir = scratch("confined");
        let connection = connect(&dir.join("app.sqlite")).unwrap();
        let other = dir.join("other.sqlite");
        for statement in [
            format!("ATTACH '{}' AS other", other.display()),
            format!("ATTACH '{}' || '' AS other", other.display()),
            format!("VACUUM INTO '{}'", other.display()),
            format!("PRAGMA temp_store_directory = '{}'", dir.display()),
            format!("PRAGMA data_store_directory = '{}'", dir.display()),
        ] {
            assert!(
                connection.execute_batch(&statement).is_err(),
                "{statement} was allowed"
            );
        }
        assert!(!other.exists(), "a statement wrote another file");
        connection
            .execute_batch(
                "CREATE TABLE t (v); INSERT INTO t VALUES (1); VACUUM; PRAGMA foreign_keys = ON",
            )
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_empty_path_is_refused() {
        assert!(connect(Path::new("")).is_err());
    }

    #[test]
    fn a_write_waiting_for_a_lock_past_the_deadline_never_lands() {
        let dir = scratch("locked");
        let file = dir.join("app.sqlite");
        let holder = connect(&file).unwrap();
        holder
            .execute_batch("CREATE TABLE t (v); BEGIN IMMEDIATE")
            .unwrap();

        let writer = connect(&file).unwrap();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(300);
        let waiting = std::thread::spawn(move || {
            within(&writer, Some(deadline), |c| {
                c.execute("INSERT INTO t VALUES (1)", [])
            })
        });
        std::thread::sleep(Duration::from_millis(600));
        holder.execute_batch("COMMIT").unwrap();

        let error = waiting.join().unwrap().unwrap_err();
        assert!(error.to_string().contains("deadline"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2));
        let rows: i64 = holder
            .query_row("SELECT count(*) FROM t", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0, "the timed-out write landed");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stale_snapshot_is_not_mistaken_for_the_deadline() {
        let dir = scratch("snapshot");
        let file = dir.join("app.sqlite");
        let reader = connect(&file).unwrap();
        reader
            .execute_batch("CREATE TABLE t (v); INSERT INTO t VALUES (1)")
            .unwrap();
        let count = |c: &rusqlite::Connection| -> i64 {
            c.query_row("SELECT count(*) FROM t", [], |row| row.get(0))
                .unwrap()
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        within(&reader, Some(deadline), |c| {
            c.execute_batch("BEGIN")?;
            Ok(count(c))
        })
        .unwrap();
        connect(&file)
            .unwrap()
            .execute("INSERT INTO t VALUES (2)", [])
            .unwrap();

        let started = Instant::now();
        let stale = within(&reader, Some(deadline), |c| {
            c.execute("INSERT INTO t VALUES (3)", [])
        })
        .unwrap_err();
        assert!(!stale.to_string().contains("deadline"), "{stale}");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            !reader.is_autocommit(),
            "the read transaction was rolled back"
        );
        assert_eq!(count(&reader), 1);
        reader.execute_batch("ROLLBACK").unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_commit_after_the_deadline_rolls_back() {
        let dir = scratch("commit");
        let connection = connect(&dir.join("app.sqlite")).unwrap();
        connection.execute_batch("CREATE TABLE t (v)").unwrap();
        let count = |c: &rusqlite::Connection| -> i64 {
            c.query_row("SELECT count(*) FROM t", [], |row| row.get(0))
                .unwrap()
        };

        let deadline = Instant::now() + Duration::from_millis(100);
        let late = within(&connection, Some(deadline), |c| {
            c.execute_batch("BEGIN; INSERT INTO t VALUES (1)")?;
            std::thread::sleep(Duration::from_millis(200));
            c.execute_batch("COMMIT")
        });
        assert!(late.is_err());
        assert!(connection.is_autocommit());
        assert_eq!(
            count(&connection),
            0,
            "a commit decided after the deadline landed"
        );

        // A transaction left open when the deadline passes rolls back at the next call.
        let deadline = Instant::now() + Duration::from_millis(100);
        within(&connection, Some(deadline), |c| {
            c.execute_batch("BEGIN; INSERT INTO t VALUES (1)")
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(within(&connection, Some(deadline), |c| c.execute_batch("COMMIT")).is_err());
        assert!(connection.is_autocommit());

        // The next request's calls run without the last one's deadline.
        within(&connection, None, |c| {
            c.execute("INSERT INTO t VALUES (1)", [])
        })
        .unwrap();
        assert_eq!(count(&connection), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_statement_running_at_the_deadline_is_interrupted() {
        let dir = scratch("running");
        let connection = connect(&dir.join("app.sqlite")).unwrap();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(200);
        let result = within(&connection, Some(deadline), |c| {
            c.query_row(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) FROM n",
                [],
                |row| row.get::<_, i64>(0),
            )
        });
        assert!(result.is_err());
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
