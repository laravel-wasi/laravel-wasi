//! Bridge between [`crate::Sql`] and [`sqlx_wasi::SqlTransport`].
//!
//! Any target adapter implementing [`crate::Sql`] (Cloudflare Workers D1, Fermyon Spin SQLite,
//! `laravel-wasi` host SQLite, or an in-memory test fake) can be wrapped in
//! [`PlatformSqlTransport`] and passed directly to `ConnectionConfig::wasi_transport` or
//! registered by name via [`register_platform_sql`].

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx_wasi::{
    SqlError as TransportError, SqlQueryResult as TransportQueryResult, SqlRow as TransportRow,
    SqlStatement as TransportStatement, SqlTransport, SqlValue as TransportValue,
};

use crate::{Platform, Sql, SqlError, SqlQueryResult, SqlRow, SqlStatement, SqlValue};

type SessionOpener = Arc<dyn Fn() -> Result<Arc<dyn Sql>, SqlError> + Send + Sync>;

/// Adapts any [`crate::Sql`] capability into a [`sqlx_wasi::SqlTransport`].
#[derive(Clone)]
pub struct PlatformSqlTransport {
    sql: Arc<dyn Sql>,
    session_opener: Option<SessionOpener>,
    interactive_transactions: bool,
}

impl fmt::Debug for PlatformSqlTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlatformSqlTransport")
            .field("sql", &self.sql)
            .field("interactive_transactions", &self.interactive_transactions)
            .field("has_session_opener", &self.session_opener.is_some())
            .finish()
    }
}

impl PlatformSqlTransport {
    /// Wraps a [`crate::Sql`] provider as a batch-only [`SqlTransport`] (suitable for D1 and
    /// stateless host SQL providers where interactive `BEGIN`/`COMMIT` across calls is unavailable).
    #[must_use]
    pub fn new(sql: Arc<dyn Sql>) -> Self {
        Self {
            sql,
            session_opener: None,
            interactive_transactions: false,
        }
    }

    /// Wraps a [`crate::Sql`] provider that supports interactive `BEGIN`/`COMMIT`/`ROLLBACK`
    /// transactions across sequential `execute` calls.
    #[must_use]
    pub fn interactive(sql: Arc<dyn Sql>) -> Self {
        Self {
            sql,
            session_opener: None,
            interactive_transactions: true,
        }
    }

    /// Opens a named [`crate::Sql`] capability from `platform` and wraps it as a
    /// [`PlatformSqlTransport`].
    ///
    /// When `interactive_transactions` is `true`, [`SqlTransport::open_session`] opens a fresh
    /// underlying [`crate::Sql`] handle from `platform` so concurrent or `outside_transaction()`
    /// connections do not share an active SQLite transaction handle. This assumes `platform.sql(name)`
    /// connects to the same shared/file-backed database across handles (as in `laravel-wasi` host
    /// and file-backed Spin SQLite); for a single-handle in-memory SQLite binding, construct via
    /// [`PlatformSqlTransport::new`] instead so leases reuse that handle.
    ///
    /// # Errors
    ///
    /// Returns any [`SqlError`] produced by [`Platform::sql`].
    pub fn from_platform(
        platform: Arc<dyn Platform>,
        name: impl Into<String>,
        interactive_transactions: bool,
    ) -> Result<Self, SqlError> {
        let name = name.into();
        let sql = platform.sql(&name)?;
        let session_opener = if interactive_transactions {
            let platform = Arc::clone(&platform);
            Some(Arc::new(move || platform.sql(&name)) as SessionOpener)
        } else {
            None
        };
        Ok(Self {
            sql,
            session_opener,
            interactive_transactions,
        })
    }

    /// Returns a reference to the underlying [`crate::Sql`] capability.
    #[must_use]
    pub fn inner(&self) -> &Arc<dyn Sql> {
        &self.sql
    }
}

/// Converts a [`TransportValue`] into a [`SqlValue`].
#[must_use]
pub fn transport_to_sql_value(value: &TransportValue) -> SqlValue {
    match value {
        TransportValue::Null => SqlValue::Null,
        TransportValue::Integer(v) => SqlValue::Integer(*v),
        TransportValue::Real(v) => SqlValue::Real(*v),
        TransportValue::Text(v) => SqlValue::Text(v.clone()),
        TransportValue::Blob(v) => SqlValue::Blob(v.clone()),
    }
}

/// Converts a [`SqlValue`] into a [`TransportValue`].
#[must_use]
pub fn sql_to_transport_value(value: SqlValue) -> TransportValue {
    match value {
        SqlValue::Null => TransportValue::Null,
        SqlValue::Integer(v) => TransportValue::Integer(v),
        SqlValue::Real(v) => TransportValue::Real(v),
        SqlValue::Text(v) => TransportValue::Text(v),
        SqlValue::Blob(v) => TransportValue::Blob(v),
    }
}

/// Converts a [`SqlQueryResult`] into a [`TransportQueryResult`].
#[must_use]
pub fn sql_to_transport_result(result: SqlQueryResult) -> TransportQueryResult {
    TransportQueryResult {
        columns: result.columns,
        rows: result
            .rows
            .into_iter()
            .map(|row| TransportRow {
                values: row.values.into_iter().map(sql_to_transport_value).collect(),
            })
            .collect(),
        rows_affected: result.rows_affected,
        last_insert_rowid: result.last_insert_rowid,
    }
}

/// Converts a [`TransportQueryResult`] into a [`SqlQueryResult`].
#[must_use]
pub fn transport_to_sql_result(result: TransportQueryResult) -> SqlQueryResult {
    SqlQueryResult {
        columns: result.columns,
        rows: result
            .rows
            .into_iter()
            .map(|row| SqlRow {
                values: row.values.iter().map(transport_to_sql_value).collect(),
            })
            .collect(),
        rows_affected: result.rows_affected,
        last_insert_rowid: result.last_insert_rowid,
    }
}

/// Maps a [`SqlError`] into a [`TransportError`].
#[must_use]
pub fn sql_to_transport_error(error: SqlError) -> TransportError {
    match error {
        SqlError::NoSuchDatabase(name) => TransportError::NoSuchDatabase(name),
        SqlError::AccessDenied(msg) => TransportError::AccessDenied(msg),
        SqlError::Unsupported(msg) => TransportError::Unsupported(msg),
        SqlError::Io(msg) => TransportError::Io(msg),
        SqlError::Query(msg) => TransportError::Query(msg),
    }
}

/// Maps a [`TransportError`] into a [`SqlError`].
#[must_use]
pub fn transport_to_sql_error(error: TransportError) -> SqlError {
    match error {
        TransportError::NoSuchDatabase(name) => SqlError::NoSuchDatabase(name),
        TransportError::AccessDenied(msg) => SqlError::AccessDenied(msg),
        TransportError::Unsupported(msg) => SqlError::Unsupported(msg),
        TransportError::Io(msg) => SqlError::Io(msg),
        TransportError::Query(msg) => SqlError::Query(msg),
    }
}

/// Extracts the leading SQL keyword after skipping whitespace, `--` line comments, and `/* ... */`
/// block comments.
fn leading_sql_keyword(sql: &str) -> Option<String> {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'-' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        break;
    }
    let start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        i += 1;
    }
    if i > start {
        Some(sql[start..i].to_ascii_uppercase())
    } else {
        None
    }
}

fn check_batch_only_tx_control(sql: &str) -> Result<(), TransportError> {
    if let Some(kw) = leading_sql_keyword(sql)
        && matches!(
            kw.as_str(),
            "BEGIN" | "COMMIT" | "END" | "ROLLBACK" | "SAVEPOINT" | "RELEASE"
        )
    {
        return Err(TransportError::Unsupported(format!(
            "batch-only SQL transport does not support interactive transaction SQL (`{kw}`); \
             use sqlx transactions (flushed atomically via Sql::batch) or SqlTransport::batch"
        )));
    }
    Ok(())
}

#[async_trait]
impl SqlTransport for PlatformSqlTransport {
    fn supports_interactive_transactions(&self) -> bool {
        self.interactive_transactions
    }

    fn open_session(&self) -> Option<Arc<dyn SqlTransport>> {
        if !self.interactive_transactions {
            return None;
        }
        let opener = self.session_opener.as_ref()?;
        let sql = opener().ok()?;
        Some(Arc::new(Self {
            sql,
            session_opener: Some(Arc::clone(opener)),
            interactive_transactions: true,
        }))
    }

    async fn execute(&self, sql: &str, params: &[TransportValue]) -> Result<TransportQueryResult, TransportError> {
        if !self.interactive_transactions {
            check_batch_only_tx_control(sql)?;
        }
        let converted: Vec<SqlValue> = params.iter().map(transport_to_sql_value).collect();
        let result = self
            .sql
            .execute(sql, &converted)
            .await
            .map_err(sql_to_transport_error)?;
        Ok(sql_to_transport_result(result))
    }

    async fn batch(&self, statements: &[TransportStatement]) -> Result<Vec<TransportQueryResult>, TransportError> {
        if !self.interactive_transactions {
            for stmt in statements {
                check_batch_only_tx_control(&stmt.sql)?;
            }
        }
        let converted: Vec<SqlStatement> = statements
            .iter()
            .map(|stmt| SqlStatement {
                sql: stmt.sql.clone(),
                params: stmt.params.iter().map(transport_to_sql_value).collect(),
            })
            .collect();
        let results = self.sql.batch(&converted).await.map_err(sql_to_transport_error)?;
        Ok(results.into_iter().map(sql_to_transport_result).collect())
    }
}

/// Adapts any [`sqlx_wasi::SqlTransport`] (such as [`sqlx_wasi::MemorySqlTransport`]) into a
/// [`crate::Sql`] capability for tests and local harnesses.
#[derive(Debug, Clone)]
pub struct TransportAsSql {
    transport: Arc<dyn SqlTransport>,
}

impl TransportAsSql {
    /// Wraps a [`SqlTransport`] as a [`crate::Sql`] provider.
    #[must_use]
    pub fn new(transport: Arc<dyn SqlTransport>) -> Self {
        Self { transport }
    }
}

#[async_trait]
impl Sql for TransportAsSql {
    async fn execute(&self, statement: &str, params: &[SqlValue]) -> Result<SqlQueryResult, SqlError> {
        let converted: Vec<TransportValue> = params.iter().cloned().map(sql_to_transport_value).collect();
        let result = self
            .transport
            .execute(statement, &converted)
            .await
            .map_err(transport_to_sql_error)?;
        Ok(transport_to_sql_result(result))
    }

    async fn batch(&self, statements: &[SqlStatement]) -> Result<Vec<SqlQueryResult>, SqlError> {
        let converted: Vec<TransportStatement> = statements
            .iter()
            .map(|stmt| TransportStatement {
                sql: stmt.sql.clone(),
                params: stmt.params.iter().cloned().map(sql_to_transport_value).collect(),
            })
            .collect();
        let results = self.transport.batch(&converted).await.map_err(transport_to_sql_error)?;
        Ok(results.into_iter().map(transport_to_sql_result).collect())
    }
}

/// Opens a named [`crate::Sql`] capability from `platform` and registers it in the
/// `sqlx-wasi` global transport registry under `name` so URLs like `d1://<name>` or
/// `wasi-sqlite://<name>` resolve to it.
///
/// # Errors
///
/// Returns any [`SqlError`] produced by [`Platform::sql`].
pub fn register_platform_sql(
    platform: &dyn Platform,
    name: &str,
    interactive_transactions: bool,
) -> Result<Arc<PlatformSqlTransport>, SqlError> {
    let sql = platform.sql(name)?;
    let transport = Arc::new(if interactive_transactions {
        PlatformSqlTransport::interactive(sql)
    } else {
        PlatformSqlTransport::new(sql)
    });
    sqlx_wasi::register_transport(name, Arc::clone(&transport) as Arc<dyn SqlTransport>);
    Ok(transport)
}

/// Like [`register_platform_sql`], but retains `platform` so interactive transports can open
/// isolated SQL connections via [`SqlTransport::open_session`].
///
/// # Errors
///
/// Returns any [`SqlError`] produced by [`Platform::sql`].
pub fn register_platform_sql_shared(
    platform: Arc<dyn Platform>,
    name: &str,
    interactive_transactions: bool,
) -> Result<Arc<PlatformSqlTransport>, SqlError> {
    let transport = Arc::new(PlatformSqlTransport::from_platform(
        platform,
        name,
        interactive_transactions,
    )?);
    sqlx_wasi::register_transport(name, Arc::clone(&transport) as Arc<dyn SqlTransport>);
    Ok(transport)
}

/// Opens a Spin or `laravel-wasi` host SQLite database (`fermyon:spin/sqlite`) as an interactive
/// [`PlatformSqlTransport`] with per-session connection isolation via [`SqlTransport::open_session`].
///
/// # Errors
///
/// Returns [`SqlError::NoSuchDatabase`] or [`SqlError::AccessDenied`] if `name` is not bound.
#[cfg(all(target_arch = "wasm32", target_os = "wasi", feature = "runtime-wasi"))]
pub fn open_spin_sqlite(name: &str) -> Result<Arc<PlatformSqlTransport>, SqlError> {
    let platform: Arc<dyn Platform> = Arc::new(crate::spin::SpinPlatform::new());
    Ok(Arc::new(PlatformSqlTransport::from_platform(platform, name, true)?))
}

/// Opens and registers a Spin or `laravel-wasi` host SQLite database under `name` so URLs like
/// `wasi-sqlite://<name>` resolve to it.
///
/// # Errors
///
/// Returns [`SqlError::NoSuchDatabase`] or [`SqlError::AccessDenied`] if `name` is not bound.
#[cfg(all(target_arch = "wasm32", target_os = "wasi", feature = "runtime-wasi"))]
pub fn register_spin_sqlite(name: &str) -> Result<Arc<PlatformSqlTransport>, SqlError> {
    let platform: Arc<dyn Platform> = Arc::new(crate::spin::SpinPlatform::new());
    register_platform_sql_shared(platform, name, true)
}

/// Opens a Cloudflare D1 binding from `env` as a batch-only [`PlatformSqlTransport`].
///
/// # Documented D1 limits
///
/// - **Batch-only transactions:** D1 does not support interactive `BEGIN`/`COMMIT` across
///   round-trips. `sqlx` transactions buffer writes and flush them atomically via `D1Database::batch`
///   on commit; raw `BEGIN`/`COMMIT`/`ROLLBACK` statements fail with [`SqlError::Unsupported`].
/// - **No `RETURNING` inside transactions:** DML with `RETURNING` inside a batch-only transaction
///   fails closed with [`SqlError::Unsupported`].
/// - **Reads inside transactions:** queries inside a batch-only transaction see committed state,
///   not buffered uncommitted writes.
/// - **Number precision:** integers beyond `±2^53` cannot be bound to D1 and fail with a clear error;
///   whole floats (`2.0`) round-trip through JS numbers as integers (`sqlx-wasi` decodes them back
///   into `f64`).
/// - **Column metadata:** duplicate column names collapse in D1's JS object row representation, and
///   empty result sets carry no column names.
///
/// # Errors
///
/// Returns [`SqlError::NoSuchDatabase`] if `binding` is not bound in `env`.
#[cfg(all(target_arch = "wasm32", not(target_os = "wasi"), feature = "runtime-workers"))]
pub fn open_d1(env: &worker::Env, binding: &str) -> Result<Arc<PlatformSqlTransport>, SqlError> {
    let platform: Arc<dyn Platform> = Arc::new(crate::workers::WorkersPlatform::new(env.clone()));
    Ok(Arc::new(PlatformSqlTransport::from_platform(platform, binding, false)?))
}

/// Opens and registers a Cloudflare D1 binding under `binding` so URLs like `d1://<binding>`
/// resolve to it.
///
/// # Errors
///
/// Returns [`SqlError::NoSuchDatabase`] if `binding` is not bound in `env`.
#[cfg(all(target_arch = "wasm32", not(target_os = "wasi"), feature = "runtime-workers"))]
pub fn register_d1(env: &worker::Env, binding: &str) -> Result<Arc<PlatformSqlTransport>, SqlError> {
    let platform: Arc<dyn Platform> = Arc::new(crate::workers::WorkersPlatform::new(env.clone()));
    register_platform_sql_shared(platform, binding, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::MemoryPlatform;
    use sqlx_wasi::MemorySqlTransport;

    #[tokio::test]
    async fn round_trips_platform_sql_through_sqlx_wasi() {
        let engine = Arc::new(MemorySqlTransport::new());
        let sql: Arc<dyn Sql> = Arc::new(TransportAsSql::new(engine));
        let transport = PlatformSqlTransport::interactive(sql);
        assert!(transport.supports_interactive_transactions());

        let result = transport
            .execute(
                "CREATE TABLE notes (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT UNIQUE)",
                &[],
            )
            .await
            .expect("create");
        assert_eq!(result.rows_affected, 0);

        let inserted = transport
            .execute(
                "INSERT INTO notes (body) VALUES (?)",
                &[TransportValue::Text("hello".to_owned())],
            )
            .await
            .expect("insert");
        assert_eq!(inserted.last_insert_rowid, Some(1));

        let dup = transport
            .execute(
                "INSERT INTO notes (body) VALUES (?)",
                &[TransportValue::Text("hello".to_owned())],
            )
            .await
            .expect_err("duplicate must fail");
        assert!(
            matches!(dup, TransportError::Query(ref msg) if msg.contains("UNIQUE constraint failed")),
            "expected unique constraint error, got: {dup:?}"
        );

        let platform = MemoryPlatform::new();
        let mem = platform.add_sql("platform-bridge-test");
        mem.push_response(Ok(SqlQueryResult {
            columns: vec!["n".to_owned()],
            rows: vec![SqlRow {
                values: vec![SqlValue::Integer(42)],
            }],
            rows_affected: 0,
            last_insert_rowid: None,
        }));
        let registered = register_platform_sql(&platform, "platform-bridge-test", false).expect("register");
        assert!(!registered.supports_interactive_transactions());
        let fetched = registered.execute("SELECT 42 AS n", &[]).await.expect("select");
        assert_eq!(fetched.rows[0].values[0], TransportValue::Integer(42));

        sqlx_wasi::unregister_transport("platform-bridge-test");
    }

    #[tokio::test]
    async fn batch_only_transport_rejects_raw_tx_control_with_clear_error() {
        let engine = Arc::new(MemorySqlTransport::new());
        let sql: Arc<dyn Sql> = Arc::new(TransportAsSql::new(engine));
        let transport = PlatformSqlTransport::new(sql);
        assert!(!transport.supports_interactive_transactions());

        for stmt in [
            "BEGIN",
            "/* comment */ BEGIN IMMEDIATE",
            "-- line comment\nCOMMIT",
            "ROLLBACK",
            "SAVEPOINT sp1",
            "RELEASE sp1",
        ] {
            let err = transport
                .execute(stmt, &[])
                .await
                .expect_err("raw tx control must fail on batch-only transport");
            assert!(
                matches!(err, TransportError::Unsupported(ref msg) if msg.contains("batch-only")),
                "expected Unsupported error for `{stmt}`, got: {err:?}"
            );
        }

        let batch_err = transport
            .batch(&[TransportStatement {
                sql: "BEGIN".to_owned(),
                params: Vec::new(),
            }])
            .await
            .expect_err("raw tx control inside batch must fail");
        assert!(
            matches!(batch_err, TransportError::Unsupported(_)),
            "expected Unsupported error for batch BEGIN, got: {batch_err:?}"
        );
    }

    #[tokio::test]
    async fn shared_platform_transport_opens_isolated_sessions_for_interactive_mode() {
        let platform = Arc::new(MemoryPlatform::new());
        let _mem = platform.add_sql("shared-session-test");

        let interactive =
            register_platform_sql_shared(Arc::clone(&platform) as Arc<dyn Platform>, "shared-session-test", true)
                .expect("register interactive");
        assert!(interactive.supports_interactive_transactions());
        assert!(interactive.open_session().is_some());

        let batch_only = PlatformSqlTransport::from_platform(
            Arc::clone(&platform) as Arc<dyn Platform>,
            "shared-session-test",
            false,
        )
        .expect("open batch-only");
        assert!(!batch_only.supports_interactive_transactions());
        assert!(batch_only.open_session().is_none());

        sqlx_wasi::unregister_transport("shared-session-test");
    }
}
