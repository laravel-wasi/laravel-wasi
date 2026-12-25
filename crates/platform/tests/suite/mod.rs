//! The contract every platform adapter keeps, written once against [`Platform`] and run inside each
//! host: the Spin fixture and the workerd fixture both include this file.

use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;

use laravel_platform::{Platform, SqlStatement, SqlValue};

/// What the host running the suite has bound, by the names its manifest gives them.
#[derive(Clone, Copy)]
pub struct Bindings {
    /// A SQL database.
    pub sql: &'static str,
    /// A key-value store.
    pub kv: &'static str,
    /// A blob disk, on a platform that has one.
    pub blob: Option<&'static str>,
    /// A name that is bound to nothing.
    pub missing: &'static str,
    /// A variable the manifest defines, and its value.
    pub variable: (&'static str, &'static str),
}

type Outcome<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + 'a>>;
type Case = for<'a> fn(&'a dyn Platform, Bindings) -> Outcome<'a>;

const CASES: &[(&str, Case)] = &[
    ("sql round-trips every value type", |p, b| Box::pin(sql_values(p, b))),
    ("sql reports changes and the last row id", |p, b| {
        Box::pin(sql_counts(p, b))
    }),
    ("sql batch commits every statement", |p, b| {
        Box::pin(batch_commits(p, b))
    }),
    ("sql batch that fails changes nothing", |p, b| {
        Box::pin(batch_rolls_back(p, b))
    }),
    ("sql refuses a statement that is not SQL", |p, b| {
        Box::pin(sql_rejects(p, b))
    }),
    ("sql stores a large integer exactly or refuses it", |p, b| {
        Box::pin(sql_large_integers(p, b))
    }),
    ("kv sets, gets, lists and deletes", |p, b| Box::pin(kv_round_trip(p, b))),
    ("blob stores and lists objects, where there is a disk", |p, b| {
        Box::pin(blob_round_trip(p, b))
    }),
    ("a name bound to nothing is an error", |p, b| {
        Box::pin(missing_names(p, b))
    }),
    ("variables read what the manifest defines", |p, b| {
        Box::pin(variables(p, b))
    }),
    ("the clock reads the present and never goes back", |p, b| {
        Box::pin(clock(p, b))
    }),
    ("random bytes differ between draws", |p, b| Box::pin(random(p, b))),
];

/// Runs every case, returning whether all passed and a line per case.
pub async fn run(platform: &dyn Platform, bindings: Bindings) -> (bool, String) {
    let mut report = String::new();
    let mut failed = 0;
    for (name, case) in CASES {
        match case(platform, bindings).await {
            Ok(()) => _ = writeln!(report, "ok   {name}"),
            Err(error) => {
                failed += 1;
                _ = writeln!(report, "FAIL {name}: {error}");
            }
        }
    }
    _ = writeln!(report, "platform: {} passed, {failed} failed", CASES.len() - failed);
    (failed == 0, report)
}

fn check(condition: bool, message: impl FnOnce() -> String) -> Result<(), String> {
    if condition { Ok(()) } else { Err(message()) }
}

fn text<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

fn statement(sql: &str, params: Vec<SqlValue>) -> SqlStatement {
    SqlStatement {
        sql: sql.to_owned(),
        params,
    }
}

/// A fresh, empty table: the database outlives one run of the suite.
async fn table(platform: &dyn Platform, bindings: Bindings, name: &str, columns: &str) -> Result<(), String> {
    let sql = platform.sql(bindings.sql).map_err(text)?;
    sql.execute(&format!("DROP TABLE IF EXISTS {name}"), &[])
        .await
        .map_err(text)?;
    sql.execute(&format!("CREATE TABLE {name} ({columns})"), &[])
        .await
        .map_err(text)?;
    Ok(())
}

async fn count(platform: &dyn Platform, bindings: Bindings, table: &str) -> Result<SqlValue, String> {
    let sql = platform.sql(bindings.sql).map_err(text)?;
    let result = sql
        .execute(&format!("SELECT COUNT(*) AS total FROM {table}"), &[])
        .await
        .map_err(text)?;
    result
        .rows
        .first()
        .and_then(|row| row.values.first().cloned())
        .ok_or_else(|| "COUNT(*) returned no row".to_owned())
}

async fn sql_values(platform: &dyn Platform, bindings: Bindings) -> Result<(), String> {
    table(
        platform,
        bindings,
        "contract_values",
        "i INTEGER, r REAL, t TEXT, b BLOB, n TEXT",
    )
    .await?;
    let sql = platform.sql(bindings.sql).map_err(text)?;
    let stored = vec![
        SqlValue::Integer(-42),
        SqlValue::Real(1.5),
        SqlValue::Text("héllo".to_owned()),
        SqlValue::Blob(vec![0, 1, 254, 255]),
        SqlValue::Null,
    ];
    sql.execute(
        "INSERT INTO contract_values (i, r, t, b, n) VALUES (?, ?, ?, ?, ?)",
        &stored,
    )
    .await
    .map_err(text)?;

    let result = sql
        .execute("SELECT i, r, t, b, n FROM contract_values", &[])
        .await
        .map_err(text)?;
    check(result.columns == ["i", "r", "t", "b", "n"], || {
        format!("columns were {:?}", result.columns)
    })?;
    check(result.rows.len() == 1 && result.rows[0].values == stored, || {
        format!("rows were {:?}", result.rows)
    })
}

async fn sql_counts(platform: &dyn Platform, bindings: Bindings) -> Result<(), String> {
    table(
        platform,
        bindings,
        "contract_counts",
        "id INTEGER PRIMARY KEY, name TEXT",
    )
    .await?;
    let sql = platform.sql(bindings.sql).map_err(text)?;
    let insert = "INSERT INTO contract_counts (name) VALUES (?)";
    for name in ["a", "b"] {
        sql.execute(insert, &[SqlValue::Text(name.to_owned())])
            .await
            .map_err(text)?;
    }
    let third = sql
        .execute(insert, &[SqlValue::Text("c".to_owned())])
        .await
        .map_err(text)?;
    check(third.rows_affected == 1 && third.last_insert_rowid == Some(3), || {
        format!(
            "the third insert reported {} changed, row id {:?}",
            third.rows_affected, third.last_insert_rowid
        )
    })?;

    let updated = sql
        .execute("UPDATE contract_counts SET name = 'z' WHERE id > 1", &[])
        .await
        .map_err(text)?;
    check(updated.rows_affected == 2, || {
        format!("the update reported {} changed", updated.rows_affected)
    })
}

async fn batch_commits(platform: &dyn Platform, bindings: Bindings) -> Result<(), String> {
    table(platform, bindings, "contract_batch", "id INTEGER PRIMARY KEY").await?;
    let sql = platform.sql(bindings.sql).map_err(text)?;
    let results = sql
        .batch(&[
            statement("INSERT INTO contract_batch (id) VALUES (?)", vec![SqlValue::Integer(1)]),
            statement("INSERT INTO contract_batch (id) VALUES (?)", vec![SqlValue::Integer(2)]),
            statement("SELECT id FROM contract_batch ORDER BY id", vec![]),
            statement("DELETE FROM contract_batch WHERE id > ?", vec![SqlValue::Integer(0)]),
        ])
        .await
        .map_err(text)?;
    check(results.len() == 4, || format!("{} results came back", results.len()))?;
    let changed = [0, 1, 3].map(|index: usize| results[index].rows_affected);
    check(changed == [1, 1, 2], || {
        format!("the batch's writes reported {changed:?} changed")
    })?;
    let ids: Vec<_> = results[2].rows.iter().map(|row| row.values.clone()).collect();
    check(ids == [[SqlValue::Integer(1)], [SqlValue::Integer(2)]], || {
        format!("the batch read back {ids:?}")
    })
}

async fn batch_rolls_back(platform: &dyn Platform, bindings: Bindings) -> Result<(), String> {
    table(platform, bindings, "contract_atomic", "id INTEGER PRIMARY KEY").await?;
    let sql = platform.sql(bindings.sql).map_err(text)?;
    let insert = |id| {
        statement(
            "INSERT INTO contract_atomic (id) VALUES (?)",
            vec![SqlValue::Integer(id)],
        )
    };
    // The third statement breaks the primary key, after two that succeeded.
    let outcome = sql.batch(&[insert(1), insert(2), insert(1)]).await;
    check(outcome.is_err(), || "the batch succeeded".to_owned())?;
    let total = count(platform, bindings, "contract_atomic").await?;
    check(total == SqlValue::Integer(0), || format!("{total:?} rows were kept"))?;

    // The connection is usable again, and not inside a transaction left open.
    sql.batch(&[insert(7)]).await.map_err(text)?;
    let total = count(platform, bindings, "contract_atomic").await?;
    check(total == SqlValue::Integer(1), || {
        format!("{total:?} rows after a second batch")
    })
}

async fn sql_rejects(platform: &dyn Platform, bindings: Bindings) -> Result<(), String> {
    let sql = platform.sql(bindings.sql).map_err(text)?;
    let outcome = sql.execute("SELEKT nothing", &[]).await;
    check(outcome.is_err(), || format!("it returned {outcome:?}"))
}

/// D1 binds JavaScript numbers, which hold whole numbers exactly only up to 2^53.
async fn sql_large_integers(platform: &dyn Platform, bindings: Bindings) -> Result<(), String> {
    table(platform, bindings, "contract_large", "i INTEGER").await?;
    let sql = platform.sql(bindings.sql).map_err(text)?;
    let large = SqlValue::Integer(i64::MAX - 1);
    if sql
        .execute(
            "INSERT INTO contract_large (i) VALUES (?)",
            std::slice::from_ref(&large),
        )
        .await
        .is_err()
    {
        return Ok(());
    }
    let result = sql.execute("SELECT i FROM contract_large", &[]).await.map_err(text)?;
    check(result.rows.len() == 1 && result.rows[0].values == [large], || {
        format!("the integer was stored changed: {:?}", result.rows)
    })
}

async fn kv_round_trip(platform: &dyn Platform, bindings: Bindings) -> Result<(), String> {
    let kv = platform.kv(bindings.kv).map_err(text)?;
    for key in kv.keys(Some("contract:")).await.map_err(text)? {
        kv.delete(&key).await.map_err(text)?;
    }

    check(kv.get("contract:a").await.map_err(text)?.is_none(), || {
        "an unset key had a value".to_owned()
    })?;
    check(!kv.exists("contract:a").await.map_err(text)?, || {
        "an unset key exists".to_owned()
    })?;

    let bytes = [0_u8, 159, 146, 150, 255];
    kv.set("contract:a", &bytes).await.map_err(text)?;
    kv.set("contract:b", b"first").await.map_err(text)?;
    kv.set("contract:b", b"second").await.map_err(text)?;
    kv.set("other:c", b"c").await.map_err(text)?;

    let read = kv.get("contract:a").await.map_err(text)?;
    check(read.as_deref() == Some(&bytes[..]), || {
        format!("bytes read back as {read:?}")
    })?;
    let read = kv.get("contract:b").await.map_err(text)?;
    check(read.as_deref() == Some(&b"second"[..]), || {
        format!("an overwritten key read {read:?}")
    })?;
    check(kv.exists("contract:a").await.map_err(text)?, || {
        "a set key does not exist".to_owned()
    })?;

    let keys = kv.keys(Some("contract:")).await.map_err(text)?;
    check(keys == ["contract:a", "contract:b"], || {
        format!("prefixed keys were {keys:?}")
    })?;
    let all = kv.keys(None).await.map_err(text)?;
    check(all.iter().any(|key| key == "other:c"), || {
        format!("all keys were {all:?}")
    })?;

    kv.delete("contract:a").await.map_err(text)?;
    kv.delete("contract:a").await.map_err(text)?;
    kv.delete("other:c").await.map_err(text)?;
    let keys = kv.keys(Some("contract:")).await.map_err(text)?;
    check(keys == ["contract:b"], || format!("keys after a delete were {keys:?}"))
}

async fn blob_round_trip(platform: &dyn Platform, bindings: Bindings) -> Result<(), String> {
    let Some(disk) = bindings.blob else {
        let outcome = platform.blob("default");
        return check(outcome.is_err(), || "a platform without disks opened one".to_owned());
    };
    let blob = platform.blob(disk).map_err(text)?;
    for object in blob.list(None).await.map_err(text)? {
        blob.delete(&object.key).await.map_err(text)?;
    }

    check(blob.get("contract/a.bin").await.map_err(text)?.is_none(), || {
        "an absent object was returned".to_owned()
    })?;
    check(blob.head("contract/a.bin").await.map_err(text)?.is_none(), || {
        "an absent object had metadata".to_owned()
    })?;

    let bytes = vec![0_u8, 1, 2, 254, 255];
    let stored = blob
        .put(
            "contract/a.bin",
            bytes.clone(),
            Some("application/x-contract".to_owned()),
        )
        .await
        .map_err(text)?;
    check(stored.key == "contract/a.bin" && stored.size == 5, || {
        format!("put reported {stored:?}")
    })?;
    blob.put("contract/b.txt", b"b".to_vec(), None).await.map_err(text)?;
    blob.put("other/c.txt", b"c".to_vec(), None).await.map_err(text)?;

    let object = blob
        .get("contract/a.bin")
        .await
        .map_err(text)?
        .ok_or("the stored object was not found")?;
    check(object.bytes == bytes, || {
        format!("bytes read back as {:?}", object.bytes)
    })?;
    check(
        object.metadata.content_type.as_deref() == Some("application/x-contract") && object.metadata.size == 5,
        || format!("metadata read back as {:?}", object.metadata),
    )?;

    let head = blob
        .head("contract/a.bin")
        .await
        .map_err(text)?
        .ok_or("the stored object had no metadata")?;
    check(head.size == 5 && head.etag == object.metadata.etag, || {
        format!("head reported {head:?}")
    })?;

    let keys: Vec<_> = blob
        .list(Some("contract/"))
        .await
        .map_err(text)?
        .into_iter()
        .map(|object| object.key)
        .collect();
    check(keys == ["contract/a.bin", "contract/b.txt"], || {
        format!("prefixed objects were {keys:?}")
    })?;
    let all = blob.list(None).await.map_err(text)?;
    check(all.len() == 3, || format!("{} objects were listed", all.len()))?;

    blob.delete("contract/a.bin").await.map_err(text)?;
    blob.delete("contract/a.bin").await.map_err(text)?;
    check(blob.get("contract/a.bin").await.map_err(text)?.is_none(), || {
        "a deleted object was returned".to_owned()
    })
}

async fn missing_names(platform: &dyn Platform, bindings: Bindings) -> Result<(), String> {
    check(platform.sql(bindings.missing).is_err(), || {
        "an unbound database opened".to_owned()
    })?;
    check(platform.kv(bindings.missing).is_err(), || {
        "an unbound store opened".to_owned()
    })?;
    check(platform.blob(bindings.missing).is_err(), || {
        "an unbound disk opened".to_owned()
    })
}

async fn variables(platform: &dyn Platform, bindings: Bindings) -> Result<(), String> {
    let variables = platform.variables();
    let (name, value) = bindings.variable;
    let read = variables.get(name).map_err(text)?;
    check(read.as_deref() == Some(value), || format!("{name} read {read:?}"))?;
    let read = variables.get(bindings.missing).map_err(text)?;
    check(read.is_none(), || format!("an undefined variable read {read:?}"))
}

async fn clock(platform: &dyn Platform, _bindings: Bindings) -> Result<(), String> {
    // 2026-01-01T00:00:00Z.
    const NOT_BEFORE: u64 = 1_767_225_600_000;
    let clock = platform.clock();
    let now = clock.now_unix_millis();
    check(now > NOT_BEFORE, || format!("the wall clock read {now}"))?;

    let mut last = clock.monotonic_millis();
    for _ in 0..100 {
        let next = clock.monotonic_millis();
        check(next >= last, || {
            format!("the monotonic clock went from {last} to {next}")
        })?;
        last = next;
    }
    Ok(())
}

async fn random(platform: &dyn Platform, _bindings: Bindings) -> Result<(), String> {
    let random = platform.random();
    let first = random.bytes(32).map_err(text)?;
    let second = random.bytes(32).map_err(text)?;
    check(first.len() == 32 && second.len() == 32, || {
        "a draw was not 32 bytes".to_owned()
    })?;
    check(first != second, || "two draws were equal".to_owned())?;
    check(first.iter().any(|byte| *byte != 0), || {
        "a draw was all zeros".to_owned()
    })
}
