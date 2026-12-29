# Sessions, CSRF and authentication on WebAssembly

The framework's `web` middleware group, session guard and password hashing run unchanged on the
WebAssembly targets. This page records what is checked, where, and what password hashing costs.

## What is checked

`tests/wasi-app` is served by each host, and `scripts/lib/app-checks.sh` asks it the same questions.

| Check | `wasmtime serve` | Spin | workerd |
|---|---|---|---|
| A session persists across requests | yes (rows in PostgreSQL) | yes (encrypted cookie) | yes (encrypted cookie) |
| A write without the CSRF token gets 403; with `X-XSRF-TOKEN` it goes through | yes | yes | yes |
| `hash::make` and `hash::check` (bcrypt) | yes | yes | yes |
| `crypt::encrypt_string` and `decrypt_string` | yes | yes | yes |
| Register, `/me`, logout, wrong password (422), login | yes | yes | not yet |

Registration and login need a `users` table. A Worker has no database until `sqlx-wasi` and the D1
transport (tasks C2 and C3), so that row is checked on Wasmtime and Spin only. The tables are
made by `migrate`, which the script asks the guest to run over the console bridge.

## Session stores

| Driver | WASI | Workers |
|---|---|---|
| `cookie` | checked | checked |
| `database` | checked against PostgreSQL | after C3 |
| `file` | not checked; an instance's disk is not shared | no filesystem |
| `redis` | not checked | no sockets |

## Login limits

The framework allows five login attempts a minute for each login and client network, and answers the next
with 429. That needs two things from a deployment:

- **A shared cache.** The attempts are counted in the cache. With `CACHE_STORE=memory`, the default, each
  instance counts for itself, so the limit doesn't hold.
- **The client's address.** Without it every client counts as `0.0.0.0`, so anyone can use up the attempts for
  someone else's login.

An application from `laravel-wasi new` comes with both on `laravel-wasi-host`, Workers, and Spin with `laravel-wasi package spin`:
a SQLite database (D1 on Workers), `CACHE_STORE=database` and the cache's tables. Create the tables before anyone
logs in: on `laravel-wasi-host` with `laravel-wasi migrate`, on Spin, which has a database of its own, with
`laravel-wasi migrate --force --url <address>` and the deployment's `APP_KEY` while it runs, and on D1 with
`wrangler d1 migrations apply DB --remote`, after the first `wrangler deploy`. An application made by `v0.7.0` or earlier needs the settings below.

| Host | Where to set `CACHE_STORE=database` | The client's address |
|---|---|---|
| `laravel-wasi-host` | `[variables]` in `laravel.toml`. Without a manifest: `--env`, with PostgreSQL and `--network` | Passed on |
| Spin, with your own `spin.toml` | The component's `environment` | Set `LARAVEL_CLIENT_ADDR_HEADER = "spin-client-addr"` there too |
| Spin, with `laravel-wasi package spin` | `[variables]` in `laravel.toml`, as a value or a `default` | Passed on |
| Workers, with `workers/wrangler.toml` | `[vars]` | Passed on |
| Workers, with `laravel-wasi package workers` | `[variables]` in `laravel.toml`, as a value or a `default` | Passed on |
| `wasmtime serve`, [without the host's SQLite](targets.md#wasmtime-serve) | `--env`, with PostgreSQL, `-Scli`, `-Sinherit-network` and `-Sallow-ip-name-lookup` | Not passed on: limit logins in front of it |
| `laravel-wasi-server` | Not possible: it has no database access | Not passed on: limit logins in front of it |
| Wasmer | Not possible as packaged: each request starts with an empty database | Limit logins in front of it |

`laravel-wasi package` doesn't read the environment of the machine it runs on. It writes the value or `default` in
`laravel.toml`, such as `CACHE_STORE = { env = "CACHE_STORE", default = "database" }`, and leaves out a variable without one.

Before you use the `database` store:

- **Create its tables**, or logins fail. Add a migration that contains `laravel::cache::tables!();`, or on D1 the SQL for
  `cache` and `cache_locks` in `starter/workers/migrations/0001_initial.sql`.
- **With more than one container or machine, use a database that they all reach**, such as PostgreSQL. A local SQLite file
  counts for one container only. An application from `laravel-wasi new` needs the framework's `database-postgres` feature
  for that, and the server in [`[outbound].allowed_hosts`](host.md#outbound-hosts), or in `allowed_outbound_hosts` on Spin.

No KV store can be the cache store here, on Workers, Spin or `laravel-wasi-host`: they can't count, so logins fail.

Behind a proxy or load balancer, as on Lambda, Cloud Run and Azure, the address is the proxy's until the application
[trusts it](https://github.com/laravel-wasi/rust-framework/blob/wasi/docs/middleware.md#trusting-proxies).

## What bcrypt costs

One request to `/api/hash` hashes a password once and checks it twice, so it is three bcrypt
operations. Median wall time of seven requests on an 8-core Xeon Platinum 8259CL (2.5 GHz). A request that does no hashing takes 3–7 ms.

| `BCRYPT_ROUNDS` | `wasmtime serve` | Spin | workerd (`wrangler dev --local`) | Per operation |
|---|---|---|---|---|
| 10 | 0.28 s | 0.28 s | 0.28 s | about 0.09 s |
| 12 (the default) | 1.11 s | 1.11 s | 1.07 s | about 0.36 s |

These are local wall-clock times, not CPU time billed by Cloudflare: local workerd does not enforce
CPU limits, and Cloudflare's machines differ.

## Guidance

- **WASI hosts:** the default cost of 12 works. There is no thread pool in a guest, so hashing
  blocks the instance for its duration; that is one request, since an instance serves one at a time.
- **Workers, paid plan:** a login is one check (about 0.36 s of CPU at cost 12 on the machine
  above). That fits the paid plan's CPU limit (30 s by default), and is billed as CPU time.
- **Workers, free plan:** the limit is 10 ms of CPU per request. bcrypt at any acceptable cost does
  not fit: cost 10 is about 90 ms. Do not lower `BCRYPT_ROUNDS` to fit; use the paid plan.
