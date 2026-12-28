# The laravel-wasi host

`host/core` is a library, and for now a small binary, that serves a `wasi:http` component built with
`laravel::main!` on Wasmtime.

```sh
cargo build --release -p laravel-wasi-host-core
# With APP_KEY and DATABASE_URL in this process's environment:
laravel-wasi-host app.wasm --listen 127.0.0.1:8000 --network --env APP_KEY --env DATABASE_URL
```

`--env NAME` gives the guest this process's `NAME`; `--env NAME=value` gives it `value`, which then
sits in the process's arguments, where other users of the machine can often read it, so don't use
that form for secrets.

An application with a login also needs a cache that its instances share, or its login limit doesn't hold: see
[Login limits](auth.md#login-limits). That goes for a manifest too.

## Run with a manifest

```sh
laravel-wasi-host --manifest ./laravel.toml --listen 127.0.0.1:8000
```

```toml
[app]
name = "example"
component = "build/app.wasm"

[variables]
APP_ENV = "production"
APP_KEY = { env = "APP_KEY", secret = true }
APP_DEBUG = { env = "APP_DEBUG", default = "false" }

[database.default]
driver = "postgres"
url_env = "DATABASE_URL"

[outbound]
allowed_hosts = ["postgres://db.internal", "https://api.resend.com"]

[limits]
max_memory_mb = 256
max_body_bytes = 10485760
```

Relative `app.component` paths are relative to the manifest. A positional component path overrides
it and is relative to the current directory. Without `--manifest`, the host does not look for a
manifest and requires a positional path.

With `app.assets_dir`, relative to the manifest too, the host answers `GET` and `HEAD` for
`/build/<file>` from that directory, within a request's turn and deadline, and passes anything it
lacks to the guest. A file named with a Vite content hash, such as `app-DiwrgTda.js`, is sent as
`immutable`; any other, such as `manifest.json`, as `no-cache` with an `ETag`, and a matching
`If-None-Match` is answered `304`.

`[variables]` sets guest environment variables from literals, named host variables, or defaults
used when a host variable is unset. `--env NAME=value`, or `--env NAME` with this process's value,
overrides the named binding. For a PostgreSQL
binding, the host passes `url_env` to the guest using the already resolved guest variable of that
name, or by reading the host variable of the same name. Supply TLS options in the URL for direct
guest connections. Unresolved references fail before serving, with the manifest filename, line
and column; resolved values are not included in host diagnostics or debug output. Keep secrets
in the host environment rather than writing them as literals.

## Providers

The host implements Spin's `fermyon:spin/sqlite`, `key-value` and `variables` interfaces, so a
component built against them (see `laravel_platform::spin`) runs unchanged on Spin and here.

```toml
[database.default]
driver = "sqlite"            # opened by the guest as `default`
path = "storage/app.sqlite"  # default: .laravel/database/<name>.sqlite

[kv.default]                 # opened by the guest as `default`
path = "storage/kv.sqlite"   # default: .laravel/kv/<label>.sqlite
```

- Paths are relative to the manifest. The host creates missing files and directories before
  serving, and a file it can't open fails startup with the binding's line and column. An empty
  `path` is refused; leave it out for the default.
- A connection reaches only its own file: `ATTACH` of a file, `VACUUM INTO`, and the
  `temp_store_directory` and `data_store_directory` pragmas are refused.
- A call ends at its request's deadline: it stops waiting for another connection's lock, a
  statement still running is interrupted, and a transaction not committed by then is rolled back.
  A write the client was answered `504` for doesn't land.
- Each guest `open` of a SQLite database is its own connection, in WAL mode with a 5 second busy
  timeout, so a transaction spans the statements of one connection. Key-value stores are one
  table, `spin_key_value`, in their file, shared by every instance.

### Disks

`[storage.disks.<name>]` is served through `laravel-wasi:blob/store` (`wit/deps/blob@0.1.0`), the
host's own interface: get, head, put, delete and list by key. Spin has none, so a component that
imports it (`laravel` or `laravel_platform` with the `host-blob` feature, or the `host-app` world
in `wit/`) starts on this host only. With `laravel`'s `host-blob`, `laravel::storage::disk(name)`
is the host's disk of that name.

```toml
[storage.disks.local]
driver = "local"             # or "blob"; opened by the guest as `local`
root = "storage/app"         # default: .laravel/storage/<name>

[storage.disks.uploads]
driver = "s3"
bucket = "app-uploads"
region = "eu-west-1"         # default: us-east-1
endpoint = "http://127.0.0.1:9000"  # optional, for S3-compatible stores such as MinIO
path_style = true            # default: false
access_key_env = "AWS_ACCESS_KEY_ID"
secret_key_env = "AWS_SECRET_ACCESS_KEY"
session_token_env = "AWS_SESSION_TOKEN"  # optional
conditional_delete = "enforced"  # optional: "enforced" or "best-effort"; probed when left out
```

- A key is a `/`-separated relative path: not empty, no leading or trailing `/`, no empty, `.` or
  `..` segment, no `\` or NUL. Anything else is refused with `invalid-key`.
- A directory disk keeps each object as a plain file at its key, under `root` (relative to the
  manifest, created before serving). Its content types and partial writes are kept under
  `.laravel-wasi/` there, which no key can name and listing skips. A write lands whole: it goes to a
  new file that is renamed over the old one, and not at all if the request's deadline passes first;
  a delete likewise. Calls on one key take turns, so an object's bytes and type always match; don't
  point two hosts at one directory. Deleting a key's last object removes its emptied directories,
  so the prefix can be a key again. A link inside `root`, to a file or a directory, that leads out
  of it is refused with `access-denied`.
- An S3 disk is reached by the host, not the guest: its keys are read from the named host
  variables at startup and never reach the guest, and `[outbound].allowed_hosts` doesn't apply to
  it. Calls end at the request's deadline. A write that S3 answers after the deadline reports
  `other`, not `deadline`, since it may have landed: compare the object's etag before retrying.
  Keys ending in `/`, the folder markers other S3 tools create, are not listed.
- `delete-if` deletes an object only if its etag is still the one given, which is how a move
  deletes its source without losing a write that replaced it meanwhile. A directory disk checks
  this under the file's turn, which every key reaching that file through a linked directory
  shares, as it shares the file's content type. An S3 disk sends `If-Match`. S3 derives an
  ordinary upload's etag from its bytes, so a replacement with the same bytes passes and is
  deleted: its bytes are the ones the move copied, though a new content type is lost.
- Whether an S3 endpoint enforces `If-Match` on deletes is `conditional_delete`. `"enforced"`
  trusts it. Left out, the first `delete-if` finds out by writing and conditionally deleting a
  probe object under `.laravel-wasi/probe/`, which needs permission to do both there; listings
  skip `.laravel-wasi/`. An endpoint that ignores it, such as MinIO, then refuses `delete-if` with
  `other`, keeping the object, so a move there fails after copying. `"best-effort"` makes such an
  endpoint `head` before an unconditional delete instead, so a write landing between the two is
  lost; the host logs a warning at startup.
- `same-object` tells whether two keys, on one disk or two, are one object: the same file
  (through a link or another disk on its directory), or the same key of one bucket. Two S3 disks
  share a bucket name's bucket when their endpoints have the same host, or host names sharing an
  address, with the same port and path; with no endpoint, when their regions are in one AWS
  partition. If a name can't be looked up, `same-object` fails rather than guess. Endpoints that
  reach one store through unrelated addresses, such as two proxies, aren't recognized.
- `r2` disks are bound by Workers; this host serves none, so opening one is `no-such-disk`.
- `variables.get` reads the resolved guest variables by their lowercased names: `APP_NAME` is
  `app_name`. Secrets are readable this way, as they are in the environment.
- A database, store or variable the manifest doesn't name is `no-such-database`, `no-such-store`
  or `undefined`. Without `--manifest`, none are provided.
- PostgreSQL needs no provider: the guest connects over `wasi:sockets` to a host in
  `[outbound].allowed_hosts`.

`scripts/test-platform-host.sh` runs the platform adapter contract suite, built for Spin, under
the host.

## Commands

A guest has no command line, so its commands run over its signed console bridge,
`POST /__laravel/console` ([contracts](contracts.md), sections 2.1 and 3):

```sh
laravel-wasi-host console --manifest ./laravel.toml -- migrate --force
laravel-wasi-host console --manifest ./laravel.toml -- db:seed --force
laravel-wasi-host console --manifest ./laravel.toml -- route:list
```

The host loads the component with the manifest's guest environment, providers and outbound hosts,
signs the request with the guest's `LARAVEL_WASI_INTERNAL_KEY` or, without it, a key derived from
`APP_KEY`, and answers it in the same process; nothing listens on a port. It prints the command's
output and exits with its exit code. Commands run without prompts, so one that asks for
confirmation needs `--force`.

A command runs under the same [limits](#limits) as a request: past the request timeout (30
seconds unless the manifest or `--request-timeout` says otherwise) it is stopped and `console`
reports a `504`. Give a long migration more time with `--request-timeout`, as in
`console --manifest ./laravel.toml --request-timeout 600 -- migrate --force`, or with
`limits.request_timeout_ms`.

`--url` sends the request to a component that is already served, under `spin up`, `wasmtime serve`
or another host. Only the key comes from the manifest, its `LARAVEL_WASI_INTERNAL_KEY` and
`APP_KEY` variables, or from `--env`; the database and other bindings are the serving host's, and
aren't resolved here:

```sh
# APP_KEY is in this process's environment, where the manifest's `[variables]` reads it.
laravel-wasi-host console --url https://app.example.com --manifest ./laravel.toml -- migrate --force
# Or without a manifest: `--env APP_KEY` takes the value from the environment.
laravel-wasi-host console --url http://127.0.0.1:3000 --env APP_KEY -- migrate --force
```

The answer isn't signed, so only the connection vouches for the output and the exit code.
`https://` is checked against the system's root certificates. Plain `http://` is sent to a loopback
host (`127.0.0.0/8`, `::1` or `localhost`) and refused for any other, unless `--allow-plaintext` is
given, since anyone on the network path could read the command and change its exit code.
The address is the site's root, with no path: the bridge is at `/__laravel/console` there. An answer
longer than 64 MiB is refused.
`console` waits for the answer as long as the request timeout above, and then stops waiting
without stopping the command, which may still be running there; the serving host's own limit is
what stops it, so raise both for a long command.

The bridge refuses a request whose clock is more than a minute off the guest's, and records each
request's nonce in the guest's default database, so it needs one.

## Background triggers

When `laravel.toml` enables `[queue]` (with `driver = "database"`) or `[schedule]` (with
`enabled = true`), `laravel-wasi-host` runs in-process background loops alongside HTTP serving and
stops them cleanly on shutdown:

```toml
[queue]
driver = "database"
poll_interval_ms = 1000
max_jobs = 10
max_time_ms = 20000

[schedule]
enabled = true
tick_interval_secs = 60
```

- **Queue polling** sends signed `POST /__laravel/queue/work` ticks directly to the component,
  draining immediately when `remaining_hint` is `true` and jobs were processed, and sleeping
  `poll_interval_ms` when idle.
- `max_time_ms` limits how long a tick runs jobs. A job still running at its end is stopped: if it's
  the first job the tick ran, it counts as timed out, and otherwise it goes back to the queue for the
  next tick. Set it above the time your longest job takes, but well below `limits.request_timeout_ms`:
  a job that fails for good then runs its `failed` hook, for up to as long again, and the callbacks of a
  batch whose last job succeeds have no limit of their own.
- **Schedule ticks** send signed `POST /__laravel/schedule/run` ticks every `tick_interval_secs`
  (with missed ticks skipped).
- Both sign with `LARAVEL_WASI_INTERNAL_KEY` (or a key derived from `APP_KEY`), the same as
  `console`, and require a default database for nonce replay protection.

## Outbound hosts

`[outbound].allowed_hosts` lists what the guest may reach, as `scheme://host[:port]`. Without
`--network` it is all the guest can reach; `--network` lets it reach any host, and without a
manifest it is the only way to reach one.

- The port defaults to the scheme's: 80 for `http`, 443 for `https`, 5432 for `postgres`, 3306 for
  `mysql` and 6379 for `redis`. Other schemes, such as `tcp`, need one. A path is refused.
- The host is a name, `*.` and a name for any of its subdomains (not the name itself), an IPv4
  address, or an IPv6 address in brackets. Names and schemes are case-insensitive, and a name
  can't end in a number (`127.1` is refused).
- Requests through `wasi:http`'s outgoing handler need an entry with their scheme, name and port.
  Others fail with `HTTP-request-denied`.
- Sockets see addresses, so the host does the guest's name lookups itself. A name in the list
  resolves, and the addresses it resolved to may then be connected to by that instance, on that
  entry's port. A name not in the list fails to resolve. A name ending in `.` is looked up as
  written, so no search domain is added; a listed `localhost.` (or `*.localhost.`) is answered with
  `127.0.0.1` and `::1` without a lookup. An address in the list may be connected
  to directly, on its entry's port. The scheme of an entry doesn't limit what is sent over the
  socket.
- The guest may bind a TCP socket only to an unspecified address and port, as connecting does, and
  may not listen. UDP needs `--network`.
- An entry that isn't valid fails startup with its line and column.

## Limits

| Option | Without a manifest | What it limits |
|---|---|---|
| `--memory-limit <MiB>` | 512 | An instance's linear memory. Growth past it is refused, and the request is answered `500`. In a manifest, use `limits.max_memory_mb` (default 128). |
| `--request-timeout <seconds>` | 30 | A request, timed from when the host admits it: the wait for a turn, the request body, the instance's boot, and the response body all count. Past it the request is answered `504` and the instance is dropped, whether the guest was computing or waiting. A streamed response, such as server-sent events, is cut off when it is reached. In a manifest, use `limits.request_timeout_ms` (default 30000). |
| `--idle-timeout <seconds>` | 60 | How long an instance waits for its next request. |
| `--requests-per-instance <n>` | 1 | How many requests an instance answers, one at a time. With more than one, statics such as the booted application and its connection pool are kept between requests. |
| `--concurrent-requests <n>` | 64 | Requests answered at once. The rest wait, and the wait counts against their timeout. In a manifest, use `limits.max_concurrent_instances` (default 64). |
| `limits.max_body_bytes` | No host limit | With a manifest, the host buffers request bodies up to this limit (default 10 MiB) before dispatch, within the request timeout. Larger bodies, including chunked bodies, are answered `413`. |
| `--shutdown-timeout <seconds>` | 30 | On `SIGTERM` or ctrl-c the host stops accepting and lets requests in flight finish for this long. |

Explicit limit flags override the corresponding manifest settings. The guest gets only the
environment resolved from the manifest or named with `--env`, plus `LARAVEL_CLIENT_ADDR_HEADER`, which names
the header (`laravel-client-addr`) the host writes the peer's address in. The host ignores another value for that variable.

## High-throughput server (`laravel-wasi-server`)

For latency- and throughput-critical deployments on EC2, bare-metal Linux, or Kubernetes, `host/server/` provides `laravel-wasi-server` alongside `laravel-wasi-host`:

- Share-nothing per-CPU `SO_REUSEPORT` worker threads with local `!Send` Wasmtime instance pools and a direct linear-memory Mailbox v2 ABI.
- Pre-loaded in-RAM static asset serving (`--assets-dir <dir>` / `--assets /prefix=dir`) with `immutable` defaults on regular files and `must-revalidate` on symlinked paths/mounts.
- Per-guest OS-seeded ChaCha20 CSPRNG and opt-in native AES-NI / SHA-NI host crypto imports (`laravel:crypto`, enabled via the framework's `host-crypto` feature).
- No client address: the mailbox has no field for it, so the application sees every client as `0.0.0.0`. Limits by address, such as the framework's on logins, are then shared by all clients. Set limits in front of the server, or serve logins from `laravel-wasi-host`.
- Configurable per-request wall-clock deadlines, epoch interruption (`--epoch-path` / `--no-epoch`), memory limits, and instance reuse caps.

```sh
cargo build --release -p laravel-wasi-server
./target/release/laravel-wasi-server \
  --listen 0.0.0.0:8080 \
  --assets-dir public \
  path/to/app.wasm
```

See [Benchmarks & Budgets](benchmarks.md) for head-to-head native `laravel-rust` vs `laravel-wasi` throughput and p99 latency numbers.
