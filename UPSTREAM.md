# Upstream Tracking (`laravel/rust-framework`)

`framework/` is a fork-and-port of [`laravel/rust-framework`](https://github.com/laravel/rust-framework), MIT licensed (copyright Laravel LLC; original license preserved at `framework/LICENSE.md`).

## Imported Baseline

- **Repository:** `https://github.com/laravel/rust-framework`
- **Version:** `0.1.5`
- **Commit:** `8e5cd9b` (`Release 0.1.5`)
- **Imported:** `2026-12-03`
- **History note:** Imported as a clean snapshot tree under `framework/` (without upstream `.git` history) so the monorepo stays lightweight and `framework/` can participate in the root workspace alongside `host/`, `cli/`, `starter/`, and `conformance/`.

## Fork Hygiene Rules

To keep upstream releases mergeable with minimal conflicts:

1. **Additive `#[cfg(...)]` only.** Never rewrite or reformat upstream files. Gate native-only code with `#[cfg(feature = "runtime-native")]` (or `#[cfg(not(target_arch = "wasm32"))]`) and add WASI/Workers code next to it.
2. **New files for new behavior.** Put WASI and Workers implementations in dedicated sibling files (`wasi.rs`, `workers.rs`) rather than interleaving large blocks inside upstream modules.
3. **Preserve upstream native behavior.** Native `cargo test` in `framework/` must continue to pass unchanged.
4. **Do not rename the library.** `framework/` continues to expose lib name `laravel` so applications written against `laravel/rust` keep compiling with minimal changes.

## Local Changes to Upstream Files

Everything else under `framework/` is byte-identical to upstream, apart from the new `crates/rt` and `crates/platform`.

| File | Change |
|---|---|
| `Cargo.toml`, `crates/core/Cargo.toml` | `runtime-*` and `database-wasi` features, target-specific Tokio features, the two new crates |
| `tests/workspace_layout.rs`, `tests/module_layers.rs` | Register `crates/rt` and `crates/platform` |
| `crates/core/src/rt.rs` (new), `crates/core/src/lib.rs` | The one place core picks its runtime: Tokio natively and on WASI, `laravel_rt` on Workers |
| `crates/core/src/{task.rs,task/ticks.rs,hash/mod.rs,container/lazy.rs,clock.rs,str/random.rs,config/broadcasting.rs}` | Spawn, sleep, timeout and clock calls go through `crate::rt` |
| `crates/core/src/tls.rs`, `crates/core/Cargo.toml` | No `rustls` on Workers; `getrandom` reads from JavaScript there; the facade is a native-only dev-dependency |
| `crates/core/src/foundation/cloud.rs` | `let _ = self` instead of `drop(self)` where the stream has no destructor |
| `crates/core/src/{config/env.rs,embed.rs,context/once.rs,errors/panic.rs}` | Six tests ignored on WebAssembly: they need a temporary directory or an unwinding panic |
| `crates/search/src/search/sync.rs` | Searchable models are visited by index name, not in `inventory`'s per-target order |
| `crates/queue/src/queue/job.rs` | A duplicate-name error lists the types sorted, not in `inventory`'s per-target order |
| `crates/database/src/db/migrations/refresh.rs`, `tests/refresh_database.rs` | A test database's slot unlocks its lock file when dropped, so a process another test is spawning can't keep the slot taken; fixes an intermittent upstream test failure |
| `crates/core/tests/` (new) | Discovery suite, run natively, under Wasmtime, Spin and workerd |
| `crates/platform/src/{spin.rs,workers.rs,system.rs}` (new), `crates/platform/tests/` (new) | The Spin and Workers adapters, and their contract suite run under Spin and workerd |
| `Cargo.lock` | Regenerated for the above |
| `.github/` | Removed; CI lives in the repository root |

## Sync Procedure

When a new `laravel/rust-framework` release `<new-tag>` (`<new-sha>`) is published:

1. Fetch upstream into a temporary clone or remote:
   ```sh
   git clone --depth 1 --branch <new-tag> https://github.com/laravel/rust-framework /tmp/laravel-upstream
   ```
2. Generate the diff between the currently imported commit (`8e5cd9b`) and `<new-sha>`:
   ```sh
   git -C /tmp/laravel-upstream fetch --depth=2 origin 8e5cd9b <new-sha>
   git -C /tmp/laravel-upstream diff 8e5cd9b..<new-sha> > /tmp/upstream.patch
   ```
3. Apply the patch inside `framework/` with `--directory=framework --3way` (or review file-by-file if Cargo manifests changed):
   ```sh
   git apply --directory=framework --3way /tmp/upstream.patch
   ```
4. Resolve any conflicts while preserving all `#[cfg(feature = "runtime-*")]` gates and new `wasi.rs`/`workers.rs` modules.
5. Update the **Imported Baseline** section in this file with the new version, commit SHA, and date.
6. Run the full native test suite and the three-target CI check:
   ```sh
   just test-native
   just check-targets
   ```
