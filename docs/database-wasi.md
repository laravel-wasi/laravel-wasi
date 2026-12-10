# WASI and Cloudflare D1 Database Transports

`laravel-wasi` runs `laravel-rust-database` on Wasm targets through the `database-wasi` internal driver (`crates/database/src/db/driver/wasi.rs`), which implements SQLite SQL semantics over a pluggable `sqlx_wasi::SqlTransport` without native `rusqlite`.

## Spin and `laravel-wasi` Host SQLite

Both Spin (`fermyon:spin/sqlite@2.0.0`) and the `laravel-wasi` Wasmtime host expose SQLite through the same WIT interface.

Register a named SQLite binding before creating a `DatabaseManager` or `Application`:

```rust
use laravel_platform::sql_transport::register_spin_sqlite;

register_spin_sqlite("default")?;
// Now URL `wasi-sqlite://default` resolves to Spin / host SQLite.
```

Capabilities:
- Interactive SQL transactions (`BEGIN`, `COMMIT`, `ROLLBACK`, nested `SAVEPOINT`/`RELEASE`).
- Isolated per-session connections via `SqlTransport::open_session()` so `outside_transaction()` does not share an open transaction handle.
- `INSERT/UPDATE/DELETE ... RETURNING` inside transactions.
- Full 64-bit signed integer (`i64`) precision.

## Cloudflare Workers D1

Cloudflare D1 is exposed via `WorkersPlatform` and registered with `register_d1`:

```rust
use laravel_platform::sql_transport::register_d1;

register_d1(&env, "DB")?;
// Now URL `d1://DB` resolves to the D1 binding named `DB`.
```

### Documented D1 Limits

D1 is a remote HTTP-backed SQLite service with no interactive multi-round-trip transaction protocol. `PlatformSqlTransport` runs D1 in **batch-only** mode and fails closed with clear errors where D1 differs from local SQLite:

| Capability | Spin / Host SQLite | Cloudflare D1 |
|---|---|---|
| Schema DDL, CRUD, Query Builder, Joins | Supported | Supported |
| `tx.commit()` / `tx.rollback()` / nested savepoints | Interactive SQL (`BEGIN`/`SAVEPOINT`/`COMMIT`) | Buffered and flushed atomically via `D1Database::batch` on outermost commit |
| Reads inside an open transaction | Sees uncommitted writes in the same transaction | Sees committed state only (writes are buffered until commit) |
| `INSERT/UPDATE/DELETE ... RETURNING` inside a transaction | Supported | Fails with `SqlError::Unsupported` |
| Raw `BEGIN` / `COMMIT` / `ROLLBACK` / `SAVEPOINT` via `execute` | Supported | Fails with `SqlError::Unsupported` |
| `i64` values beyond `±2^53` | Exact 64-bit round-trip | Fails with a clear `2^53` precision error |
| Whole floats (`2.0`) | `Real(2.0)` | JS numbers round-trip whole floats as `Integer(2)`; `sqlx-wasi` decodes them back to `f64` |
| Duplicate column names / empty result column metadata | Full column metadata | Duplicate column names collapse in D1 JS object rows; empty results carry no column names |

## Verification

The same shared database suite (`crates/platform/tests/suite/database.rs`) runs in CI across all three runtimes:

- Spin (`fermyon:spin/sqlite@2.0.0`): `./scripts/test-platform-spin.sh`
- `laravel-wasi` host (`.laravel/database/default.sqlite`): `./scripts/test-platform-host.sh`
- Cloudflare `workerd` (D1): `./scripts/test-rt-workerd.sh crates/platform/tests/workerd`
