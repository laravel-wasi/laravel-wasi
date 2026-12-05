//! Bridge between [`crate::Sql`] and [`sqlx_wasi::SqlTransport`].
//!
//! Any target adapter implementing [`crate::Sql`] (Cloudflare Workers D1, Fermyon Spin SQLite,
//! `laravel-wasi` host SQLite, or an in-memory test fake) can be wrapped in
//! [`PlatformSqlTransport`] and passed directly to `ConnectionConfig::wasi_transport` or
//! registered by name via [`register_platform_sql`].

use std::sync::Arc;

use async_trait::async_trait;
use sqlx_wasi::{
    SqlError as TransportError, SqlQueryResult as TransportQueryResult, SqlRow as TransportRow,
    SqlStatement as TransportStatement, SqlTransport, SqlValue as TransportValue,
};

use crate::{Platform, Sql, SqlError, SqlQueryResult, SqlRow, SqlStatement, SqlValue};

/// Adapts any [`crate::Sql`] capability into a [`sqlx_wasi::SqlTransport`].
#[derive(Debug, Clone)]
pub struct PlatformSqlTransport {
    sql: Arc<dyn Sql>,
    interactive_transactions: bool,
}

impl PlatformSqlTransport {
    /// Wraps a [`crate::Sql`] provider as a batch-only [`SqlTransport`] (suitable for D1 and
    /// stateless host SQL providers where interactive `BEGIN`/`COMMIT` across calls is unavailable).
    #[must_use]
    pub fn new(sql: Arc<dyn Sql>) -> Self {
        Self {
            sql,
            interactive_transactions: false,
        }
    }

    /// Wraps a [`crate::Sql`] provider that supports interactive `BEGIN`/`COMMIT`/`ROLLBACK`
    /// transactions across sequential `execute` calls.
    #[must_use]
    pub fn interactive(sql: Arc<dyn Sql>) -> Self {
        Self {
            sql,
            interactive_transactions: true,
        }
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

#[async_trait]
impl SqlTransport for PlatformSqlTransport {
    fn supports_interactive_transactions(&self) -> bool {
        self.interactive_transactions
    }

    async fn execute(&self, sql: &str, params: &[TransportValue]) -> Result<TransportQueryResult, TransportError> {
        let converted: Vec<SqlValue> = params.iter().map(transport_to_sql_value).collect();
        let result = self
            .sql
            .execute(sql, &converted)
            .await
            .map_err(sql_to_transport_error)?;
        Ok(sql_to_transport_result(result))
    }

    async fn batch(&self, statements: &[TransportStatement]) -> Result<Vec<TransportQueryResult>, TransportError> {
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
}
