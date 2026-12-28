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
  instance counts for itself, and on `laravel-wasi-host` that is one request by default. Use
  `CACHE_STORE=database`, as the starter does. Set it in the file that the deployment reads:
  - `[variables]` in `laravel.toml`, for `laravel-wasi-host` and for everything that `laravel-wasi package` writes
  - the component's `environment` in `spin.toml`, if you run your own
  - `[vars]` in `workers/wrangler.toml`, if you deploy that file yourself

  With more than one container or machine, this has to be a database that they all reach, such as PostgreSQL: a local
  SQLite file counts for one container only.

  The store needs the cache tables, and logins fail without them. Create them with a migration that contains
  `laravel::cache::tables!();`, or on D1 with the SQL in `starter/workers/migrations/0001_initial.sql`.
- **The client's address.** Without it every client counts as `0.0.0.0`, so anyone can use up the attempts for
  someone else's login. `laravel-wasi-host` and Workers pass it on. On Spin, set
  `LARAVEL_CLIENT_ADDR_HEADER = "spin-client-addr"` in `spin.toml`, as `laravel-wasi package` does. `wasmtime serve` and
  `laravel-wasi-server` don't pass it on.

Behind a proxy, the address is the proxy's until the application trusts it.

On Wasmer, as `laravel-wasi package wasmer` sets it up, the limit doesn't hold: each request starts with an empty cache
and an empty in-memory database. Limit logins in front of it.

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
