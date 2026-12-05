//! Shared C3 database suite exercising `laravel-rust-database` + `sqlx-wasi` over real
//! platform SQL transports: Spin SQLite, `laravel-wasi` host SQLite, and Cloudflare D1 in workerd.

use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use laravel_database::config::database::{ConnectionConfig, Database};
use laravel_database::db::{DatabaseManager, Driver, col, is_unique_violation, values};
use laravel_platform::sql_transport::PlatformSqlTransport;
use sqlx_wasi::SqlTransport;

/// Configuration for running the C3 database suite against a registered `sqlx-wasi` transport.
#[derive(Clone)]
pub struct DbSuiteConfig {
    /// Registered `sqlx-wasi` URL (e.g. `wasi-sqlite://default` or `d1://DB`).
    pub url: String,
    /// Underlying transport for direct transport-level assertions.
    pub transport: Arc<PlatformSqlTransport>,
    /// Whether the transport supports interactive `BEGIN`/`COMMIT` transactions (`true` for
    /// Spin/host SQLite, `false` for Cloudflare D1).
    pub interactive_transactions: bool,
}

type Outcome<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>;
type Case = for<'a> fn(&'a DbSuiteConfig) -> Outcome<'a>;

const CASES: &[(&str, Case)] = &[
    ("sqlx-wasi schema, types, CRUD and unique violations", |cfg| {
        Box::pin(schema_types_and_crud(cfg))
    }),
    ("sqlx-wasi query builder, filtering, joins and aggregates", |cfg| {
        Box::pin(query_builder_and_joins(cfg))
    }),
    ("sqlx-wasi transaction commit persists atomically", |cfg| {
        Box::pin(transaction_commit(cfg))
    }),
    ("sqlx-wasi transaction rollback discards writes", |cfg| {
        Box::pin(transaction_rollback(cfg))
    }),
    ("sqlx-wasi nested savepoints commit and roll back selectively", |cfg| {
        Box::pin(nested_savepoints(cfg))
    }),
    (
        "sqlx-wasi unsupported features fail clearly per transport mode",
        |cfg| Box::pin(transport_mode_capabilities(cfg)),
    ),
    (
        "sqlx-wasi data persists across separate DatabaseManager leases",
        |cfg| Box::pin(persists_across_managers(cfg)),
    ),
];

/// Runs every C3 database case and returns `(all_passed, report)`.
pub async fn run(cfg: &DbSuiteConfig) -> (bool, String) {
    let mut report = String::new();
    let mut failed = 0;
    for (name, case) in CASES {
        match case(cfg).await {
            Ok(()) => _ = writeln!(report, "ok   {name}"),
            Err(error) => {
                failed += 1;
                _ = writeln!(report, "FAIL {name}: {error}");
            }
        }
    }
    _ = writeln!(report, "database-c3: {} passed, {failed} failed", CASES.len() - failed);
    (failed == 0, report)
}

fn check(condition: bool, message: impl FnOnce() -> String) -> Result<(), String> {
    if condition { Ok(()) } else { Err(message()) }
}

fn text<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

fn manager(cfg: &DbSuiteConfig) -> Result<DatabaseManager, String> {
    let options: sqlx_wasi::WasiConnectOptions = cfg.url.parse().map_err(text)?;
    let mut db = Database {
        default: "c3".into(),
        ..Database::default()
    };
    db.connections.insert("c3".into(), ConnectionConfig::wasi(options));
    Ok(DatabaseManager::new(&db, std::path::PathBuf::from(".")))
}

async fn schema_types_and_crud(cfg: &DbSuiteConfig) -> Result<(), String> {
    let mgr = manager(cfg)?;
    let conn = mgr.default_connection().map_err(text)?;
    check(conn.driver() == Driver::Sqlite, || {
        format!("expected Sqlite driver, got {:?}", conn.driver())
    })?;

    // WasiDb does not use sqlx::Pool: acquiring a native PoolConnection must fail clearly.
    let typed = conn.typed::<sqlx_wasi::WasiDb>().map_err(text)?;
    let pool_err = typed
        .acquire()
        .await
        .err()
        .ok_or_else(|| "WasiDb must not expose a sqlx::Pool".to_owned())?;
    check(pool_err.to_string().contains("sqlx::Pool"), || {
        format!("expected sqlx::Pool error, got: {pool_err}")
    })?;

    conn.schema().drop_if_exists("c3_items").await.map_err(text)?;
    conn.schema()
        .create("c3_items", |table| {
            table.id();
            table.string("code").unique();
            table.string("label");
            table.float("whole_num");
            table.float("frac_num");
            table.boolean("enabled");
            table.integer("opt_count").nullable();
        })
        .await
        .map_err(text)?;

    conn.query(
        "INSERT INTO c3_items (code, label, whole_num, frac_num, enabled, opt_count) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind("a1")
    .bind("Alpha")
    .bind(2.0_f64)
    .bind(3.5_f64)
    .bind(true)
    .bind(Some(7_i64))
    .statement()
    .await
    .map_err(text)?;

    conn.query(
        "INSERT INTO c3_items (code, label, whole_num, frac_num, enabled, opt_count) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind("b2")
    .bind("Beta")
    .bind(0.0_f64)
    .bind(-1.25_f64)
    .bind(false)
    .bind(Option::<i64>::None)
    .statement()
    .await
    .map_err(text)?;

    // Duplicate unique key must fail and classify as a unique violation.
    let dup = conn
        .query(
            "INSERT INTO c3_items (code, label, whole_num, frac_num, enabled, opt_count) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind("a1")
        .bind("Duplicate")
        .bind(1.0_f64)
        .bind(1.0_f64)
        .bind(true)
        .bind(Option::<i64>::None)
        .statement()
        .await
        .err()
        .ok_or_else(|| "duplicate unique code must fail".to_owned())?;
    check(is_unique_violation(&dup), || {
        format!("expected unique violation, got: {dup}")
    })?;

    let rows = conn
        .query("SELECT code, label, whole_num, frac_num, enabled, opt_count FROM c3_items ORDER BY code")
        .select()
        .await
        .map_err(text)?;
    check(rows.len() == 2, || format!("expected 2 rows, got {}", rows.len()))?;
    check(rows[0].try_get::<String>("code").map_err(text)? == "a1", || {
        "row 0 code mismatch".to_owned()
    })?;
    check(
        (rows[0].try_get::<f64>("whole_num").map_err(text)? - 2.0).abs() < 1e-9,
        || "whole_num 2.0 did not round-trip as f64".to_owned(),
    )?;
    check(
        (rows[0].try_get::<f64>("frac_num").map_err(text)? - 3.5).abs() < 1e-9,
        || "frac_num 3.5 mismatch".to_owned(),
    )?;
    check(rows[0].try_get::<bool>("enabled").map_err(text)?, || {
        "row 0 enabled should be true".to_owned()
    })?;
    check(
        rows[0].try_get::<Option<i64>>("opt_count").map_err(text)? == Some(7),
        || "row 0 opt_count should be Some(7)".to_owned(),
    )?;
    check(!rows[1].try_get::<bool>("enabled").map_err(text)?, || {
        "row 1 enabled should be false".to_owned()
    })?;
    check(
        rows[1].try_get::<Option<i64>>("opt_count").map_err(text)?.is_none(),
        || "row 1 opt_count should be None".to_owned(),
    )?;

    let updated = conn
        .query("UPDATE c3_items SET label = ? WHERE code = ?")
        .bind("Beta Updated")
        .bind("b2")
        .update()
        .await
        .map_err(text)?;
    check(updated == 1, || format!("expected 1 updated row, got {updated}"))?;

    let deleted = conn
        .query("DELETE FROM c3_items WHERE code = ?")
        .bind("b2")
        .delete()
        .await
        .map_err(text)?;
    check(deleted == 1, || format!("expected 1 deleted row, got {deleted}"))?;

    Ok(())
}

async fn query_builder_and_joins(cfg: &DbSuiteConfig) -> Result<(), String> {
    let mgr = manager(cfg)?;
    let conn = mgr.default_connection().map_err(text)?;

    conn.schema().drop_if_exists("c3_articles").await.map_err(text)?;
    conn.schema().drop_if_exists("c3_authors").await.map_err(text)?;
    conn.schema()
        .create("c3_authors", |table| {
            table.id();
            table.string("name");
        })
        .await
        .map_err(text)?;
    conn.schema()
        .create("c3_articles", |table| {
            table.id();
            table.integer("author_id");
            table.string("title");
            table.integer("views");
        })
        .await
        .map_err(text)?;

    conn.table("c3_authors")
        .insert([
            values! { "id": 1_i64, "name": "Ada" },
            values! { "id": 2_i64, "name": "Linus" },
        ])
        .await
        .map_err(text)?;
    conn.table("c3_articles")
        .insert([
            values! { "author_id": 1_i64, "title": "WASI", "views": 100_i64 },
            values! { "author_id": 1_i64, "title": "D1", "views": 250_i64 },
            values! { "author_id": 2_i64, "title": "Spin", "views": 50_i64 },
        ])
        .await
        .map_err(text)?;

    let total = conn.table("c3_articles").count().await.map_err(text)?;
    check(total == 3, || format!("expected 3 articles, got {total}"))?;

    let ada_count = conn
        .table("c3_articles")
        .filter(col("author_id").eq(1_i64))
        .count()
        .await
        .map_err(text)?;
    check(ada_count == 2, || format!("expected 2 Ada articles, got {ada_count}"))?;

    let joined = conn
        .query(
            "SELECT a.name AS author, p.title, p.views \
             FROM c3_articles p JOIN c3_authors a ON a.id = p.author_id \
             ORDER BY p.views DESC",
        )
        .select()
        .await
        .map_err(text)?;
    check(joined.len() == 3, || {
        format!("expected 3 joined rows, got {}", joined.len())
    })?;
    check(joined[0].try_get::<String>("title").map_err(text)? == "D1", || {
        "top article should be D1".to_owned()
    })?;
    check(joined[0].try_get::<String>("author").map_err(text)? == "Ada", || {
        "top author should be Ada".to_owned()
    })?;

    let deleted = conn
        .table("c3_articles")
        .filter(col("author_id").eq(2_i64))
        .delete()
        .await
        .map_err(text)?;
    check(deleted == 1, || format!("expected 1 deleted article, got {deleted}"))?;
    Ok(())
}

async fn transaction_commit(cfg: &DbSuiteConfig) -> Result<(), String> {
    let mgr = manager(cfg)?;
    let conn = mgr.default_connection().map_err(text)?;

    conn.schema().drop_if_exists("c3_tx").await.map_err(text)?;
    conn.schema()
        .create("c3_tx", |table| {
            table.id();
            table.string("label");
        })
        .await
        .map_err(text)?;

    let mut tx = conn.begin().await.map_err(text)?;
    tx.query("INSERT INTO c3_tx (label) VALUES (?)")
        .bind("first")
        .statement()
        .await
        .map_err(text)?;
    tx.query("INSERT INTO c3_tx (label) VALUES (?)")
        .bind("second")
        .statement()
        .await
        .map_err(text)?;
    tx.commit().await.map_err(text)?;

    let count = conn.table("c3_tx").count().await.map_err(text)?;
    check(count == 2, || format!("expected 2 committed rows, got {count}"))?;
    Ok(())
}

async fn transaction_rollback(cfg: &DbSuiteConfig) -> Result<(), String> {
    let mgr = manager(cfg)?;
    let conn = mgr.default_connection().map_err(text)?;

    let mut tx = conn.begin().await.map_err(text)?;
    tx.query("INSERT INTO c3_tx (label) VALUES (?)")
        .bind("must-not-persist")
        .statement()
        .await
        .map_err(text)?;
    tx.rollback().await.map_err(text)?;

    let count = conn.table("c3_tx").count().await.map_err(text)?;
    check(count == 2, || format!("expected 2 rows after rollback, got {count}"))?;
    Ok(())
}

async fn nested_savepoints(cfg: &DbSuiteConfig) -> Result<(), String> {
    let mgr = manager(cfg)?;
    let conn = mgr.default_connection().map_err(text)?;

    conn.schema().drop_if_exists("c3_sp").await.map_err(text)?;
    conn.schema()
        .create("c3_sp", |table| {
            table.id();
            table.string("step");
        })
        .await
        .map_err(text)?;

    let mut outer = conn.begin().await.map_err(text)?;
    outer
        .query("INSERT INTO c3_sp (step) VALUES (?)")
        .bind("outer")
        .statement()
        .await
        .map_err(text)?;

    {
        let mut inner_abort = outer.begin().await.map_err(text)?;
        inner_abort
            .query("INSERT INTO c3_sp (step) VALUES (?)")
            .bind("aborted")
            .statement()
            .await
            .map_err(text)?;
        inner_abort.rollback().await.map_err(text)?;
    }

    {
        let mut inner_keep = outer.begin().await.map_err(text)?;
        inner_keep
            .query("INSERT INTO c3_sp (step) VALUES (?)")
            .bind("kept")
            .statement()
            .await
            .map_err(text)?;
        inner_keep.commit().await.map_err(text)?;
    }

    outer.commit().await.map_err(text)?;

    let rows = conn
        .query("SELECT step FROM c3_sp ORDER BY id")
        .select()
        .await
        .map_err(text)?;
    let steps: Vec<String> = rows
        .iter()
        .map(|row| row.try_get::<String>("step").map_err(text))
        .collect::<Result<_, _>>()?;
    check(steps == vec!["outer", "kept"], || {
        format!("expected [\"outer\", \"kept\"], got {steps:?}")
    })?;
    Ok(())
}

async fn transport_mode_capabilities(cfg: &DbSuiteConfig) -> Result<(), String> {
    let mgr = manager(cfg)?;
    let conn = mgr.default_connection().map_err(text)?;

    conn.schema().drop_if_exists("c3_caps").await.map_err(text)?;
    conn.schema()
        .create("c3_caps", |table| {
            table.id();
            table.string("note");
            table.integer("big").nullable();
        })
        .await
        .map_err(text)?;

    let big: i64 = (1_i64 << 53) + 1;

    if cfg.interactive_transactions {
        // Interactive SQLite (Spin / laravel-wasi host): RETURNING inside a transaction works,
        // large 64-bit integers round-trip losslessly, and a transaction sees its own uncommitted
        // writes while an isolated session (open_session) does not until commit.
        let mut tx = conn.begin().await.map_err(text)?;
        let ret = tx
            .query("INSERT INTO c3_caps (note, big) VALUES (?, ?) RETURNING id, big")
            .bind("returning-ok")
            .bind(big)
            .insert_returning()
            .await
            .map_err(text)?
            .ok_or_else(|| "expected RETURNING row on interactive SQLite".to_owned())?;
        check(ret.try_get::<i64>("big").map_err(text)? == big, || {
            "large 64-bit integer did not round-trip on interactive SQLite".to_owned()
        })?;

        let visible_in_tx = tx.query("SELECT note FROM c3_caps").select().await.map_err(text)?;
        check(visible_in_tx.len() == 1, || {
            format!("expected 1 uncommitted row inside tx, got {}", visible_in_tx.len())
        })?;

        let visible_outside = conn
            .clone()
            .outside_transaction()
            .query("SELECT note FROM c3_caps")
            .select()
            .await
            .map_err(text)?;
        check(visible_outside.is_empty(), || {
            format!(
                "isolated session should not see uncommitted tx row, got {}",
                visible_outside.len()
            )
        })?;

        tx.rollback().await.map_err(text)?;

        let after_rollback = conn.query("SELECT note FROM c3_caps").select().await.map_err(text)?;
        check(after_rollback.is_empty(), || {
            format!("expected 0 rows after rollback, got {}", after_rollback.len())
        })?;
    } else {
        // Batch-only transport (Cloudflare D1):
        // 1. Raw BEGIN fails with Unsupported.
        let raw_err = cfg
            .transport
            .execute("BEGIN", &[])
            .await
            .err()
            .ok_or_else(|| "raw BEGIN must fail on batch-only transport".to_owned())?;
        check(matches!(raw_err, sqlx_wasi::SqlError::Unsupported(_)), || {
            format!("expected Unsupported for raw BEGIN, got {raw_err:?}")
        })?;

        // 2. RETURNING inside a batch-only transaction fails closed with a clear error.
        let mut tx = conn.begin().await.map_err(text)?;
        let ret_err = tx
            .query("INSERT INTO c3_caps (note, big) VALUES (?, ?) RETURNING id")
            .bind("d1-returning")
            .bind(1_i64)
            .insert_returning()
            .await
            .err()
            .ok_or_else(|| "RETURNING inside batch-only tx must fail".to_owned())?;
        check(
            ret_err.to_string().to_ascii_lowercase().contains("returning")
                || ret_err.to_string().to_ascii_lowercase().contains("unsupported"),
            || format!("expected clear RETURNING/unsupported error, got: {ret_err}"),
        )?;
        tx.rollback().await.map_err(text)?;

        // 3. Integers beyond 2^53 fail with a clear error on D1.
        let big_err = conn
            .query("INSERT INTO c3_caps (note, big) VALUES (?, ?)")
            .bind("too-big")
            .bind(big)
            .statement()
            .await
            .err()
            .ok_or_else(|| "integer > 2^53 must fail on D1".to_owned())?;
        check(big_err.to_string().contains("2^53"), || {
            format!("expected clear 2^53 error from D1, got: {big_err}")
        })?;
    }

    Ok(())
}

async fn persists_across_managers(cfg: &DbSuiteConfig) -> Result<(), String> {
    let first = manager(cfg)?;
    let conn1 = first.default_connection().map_err(text)?;
    conn1.schema().drop_if_exists("c3_persist").await.map_err(text)?;
    conn1
        .schema()
        .create("c3_persist", |table| {
            table.id();
            table.string("v");
        })
        .await
        .map_err(text)?;
    conn1
        .query("INSERT INTO c3_persist (v) VALUES (?)")
        .bind("persisted")
        .statement()
        .await
        .map_err(text)?;
    drop(conn1);
    drop(first);

    let second = manager(cfg)?;
    let conn2 = second.default_connection().map_err(text)?;
    let row = conn2
        .query("SELECT v FROM c3_persist")
        .select_one()
        .await
        .map_err(text)?
        .ok_or_else(|| "expected persisted row".to_owned())?;
    check(row.try_get::<String>("v").map_err(text)? == "persisted", || {
        "row did not persist across DatabaseManager instances".to_owned()
    })?;
    Ok(())
}
