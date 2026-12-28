# Upstream tracking

`framework/` is a git submodule: branch `wasi` of [laravel-wasi/rust-framework](https://github.com/laravel-wasi/rust-framework),
a GitHub fork of [laravel/rust-framework](https://github.com/laravel/rust-framework) (MIT, copyright Laravel LLC).
This repository pins it to one commit, never to the branch.

| Repository | Holds |
|---|---|
| `laravel-wasi/rust-framework`, branch `wasi` | An upstream release plus the small changes that let it build for WASI and Workers. Each one is listed in its [`DOORS.md`](https://github.com/laravel-wasi/rust-framework/blob/wasi/DOORS.md). |
| `laravel-wasi/laravel-wasi` (here) | Everything else: `crates/platform`, the WIT world, the manifest, the host, the CLI, the scripts and CI that test the fork on all three targets. |

## Where a change goes

- Code that upstream's crates don't have to link goes here, not in the fork.
- A change to an upstream file is a door: a feature gate or a call routed through `crate::rt`, with no logic. It goes
  on the fork's `wasi` branch and into `DOORS.md`.
- A fix upstream would want goes to upstream as a pull request, and is carried on `wasi` only until a release has it.

## Working on both at once

```sh
git clone --recurse-submodules https://github.com/laravel-wasi/laravel-wasi   # or: git submodule update --init
```

Edit `framework/` in place, on a branch off `wasi`. Push that branch to the fork and merge it there first; then commit
the new `framework` commit here. A pull request here must point at a commit that is on the fork's `wasi` branch.

## Moving to a new upstream release

1. In `framework/`: `git fetch upstream --tags`, create a staging branch from `wasi`, and run `git merge --no-ff <new tag>`.
   Conflicts can only be in the door files.
2. Drop any carried fix the release already contains, update `DOORS.md`, validate locally across all targets and runtimes,
   and fast-forward `wasi` (no force-push).
3. Here: `git add framework`, refresh affected `Cargo.lock` files, and open a pull request. CI runs upstream's native suite
   and the WASI and Workers checks against the new commit; a failure there is the list of doors to repair.

## G4 Sync Rehearsal Record

Use `scripts/rehearse-upstream-sync.py` to verify that every change on `wasi` is listed in `framework/DOORS.md` and to dry-run merging a new upstream tag in a detached worktree:

```sh
# Audit DOORS.md against the merged v0.7.0 commit (works immediately after --recurse-submodules):
python3 scripts/rehearse-upstream-sync.py

# Dry-run merging a newer upstream release tag:
git -C framework fetch https://github.com/laravel/rust-framework.git --tags
python3 scripts/rehearse-upstream-sync.py --base v0.7.0 --target <next-tag>
```

- **G4 merge (`v0.1.5` → `v0.1.6`, `7e1ad76a`):** completed with **1 conflict**, solely in `Cargo.toml` (`[workspace.dependencies]` version bump `=0.1.5` → `=0.1.6`, the first door in `DOORS.md`). Native, `wasm32-wasip2`, and `wasm32-unknown-unknown` builds all passed without any door repairs.
- **Previous merge (`v0.1.6` → `v0.2.0`, `9d3d535f`):** completed with **1 conflict**, solely in `Cargo.toml` (`[workspace.dependencies]` version bump `=0.1.6` → `=0.2.0`). Updated `starter/src/app.rs` and `tests/wasi-app/src/main.rs` for the `v0.2.0` module-level `laravel::db::migrations!(fn migrations = ...)` macro syntax.
- **Previous merge (`v0.2.0` → `v0.3.0`, `e67594d1`):** ported `database-wasi` onto upstream's new internal driver layer (`crates/database/src/db/driver/wasi.rs`, replacing `sqlx`/`Any*`/`Backend`), updated `starter/`, `tests/wasi-app/`, and `cli/src/make.rs` migrations from `AnyTransaction` to `Transaction`, and updated CSRF checks/docs from `419` to `403`.
- **Previous merge (`v0.3.0` → `v0.4.0`, `4271251a`):** merged upstream `v0.4.0` via `--no-ff` merge commit (`0e6549bc`), kept `aws-lc-rs` + `prefer-post-quantum` natively while using `ring` on `wasm32-wasip2` (avoiding an `aws-lc-sys` release-build ECDHE trap), routed `within_body_timeout` and database pool clocks through `laravel_rt`, added `Disk::path` parity and fail-closed `WasiConn::transaction_active`, and updated `UPSTREAM.md`/`DOORS.md` to the merge-commit workflow.
- **Previous merge (`v0.4.0` → `v0.5.0`, `f4b10622`):** completed with **5 conflicts**, all in door files (`Cargo.toml`, `crates/database/src/db/query.rs`, `crates/notifications/src/mail.rs`, `crates/queue/src/queue/worker.rs`, `tests/workspace_layout.rs`). Every compile check passed while Workers served no request at all: reading the new `lang` directory failed the boot there, so it now counts as empty. Also routed the new `ai` feature's clocks, timeouts, tasks and file reads through `crate::rt`, added the default disk's functions such as `storage::put` to `storage/wasm.rs`, and stopped pinging idle batch-only connections such as D1's, which `v0.5.0` does after one second rather than one minute.
- **Latest merge (`v0.5.0` → `v0.7.0`, `8336a86f`, with `v0.6.0`):** completed with **21 conflicts**, all in door files. Dropped the carried SQLite test-slot and socket-test fixes for upstream's own, moved `vendor/vite` to 0.1.2, and brought `Row::raw`, IP address columns and `storage::delete_many` to WebAssembly. `make:model` now names tables with upstream's `laravel-rust-inflector`, since `#[model]` infers names by its new rules.
