# Frozen Contracts (Wave 0, W0-5)

This document freezes the guest/host boundary for `laravel-wasi`: the WASI component world, the reserved internal routes, and their request signing scheme. Changes to this contract require integrator approval.

---

## 1. WASI Component World (`wit/`)

Target: `wasm32-wasip2` (`runtime-wasi`).

Pinned interface versions:

| Interface | Package & Version | Purpose |
|---|---|---|
| Incoming HTTP | `wasi:http/incoming-handler@0.2.0` (export) | Entry point for every HTTP request and reserved route |
| Standard WASI 0.2 | `wasi:cli/imports@0.2.0`, `wasi:sockets@0.2.0`, `wasi:clocks@0.2.0`, `wasi:random@0.2.0` | Tokio current-thread runtime, direct SQLx Postgres, hyper+rustls outbound HTTP/HTTPS |
| Host SQLite | `fermyon:spin/sqlite@2.0.0` | Host-managed SQLite via `sqlx-wasi` (Track C2/C3) |
| Host Key-Value | `fermyon:spin/key-value@2.0.0` | Cache, sessions, rate-limit counters, schedule overlap locks |
| Host Variables | `fermyon:spin/variables@2.0.0` | Config and secret variables (`APP_KEY`, `DATABASE_URL`, etc.) |

The Spin 2.0.0 WIT definitions are vendored under `wit/deps/spin@2.0.0/` and referenced by `wit/world.wit` (`laravel-wasi:app@0.1.0`). Because `laravel-wasi` reuses Spin's 2.0.0 WIT interfaces (decision D-3), one compiled `.wasm` component runs on both the `laravel-wasi` host and Spin 4.x.

### One-Executor Rule

Inside the `wasi` guest (verified in `PLAN.md` V1a–V1b and V6a–V6e):

1. The `wasi:http/incoming-handler` entry wraps request dispatch AND response body frame polling in a per-request `tokio::runtime::Builder::new_current_thread().enable_all()` runtime.
2. Application and framework code **must only await Tokio futures** (and pure futures) inside that runtime.
3. `wstd` / `wasi:http` outbound futures **must never** be awaited inside `Runtime::block_on` (they stall because Tokio does not drive wstd's reactor). Outbound HTTP on WASI uses `hyper` + `rustls` over Tokio sockets (`wasi:sockets`).

---

## 2. Reserved Internal Routes

WebAssembly guests do not run background daemons or interactive terminals. The host (or platform trigger: `laravel-wasi` host triggers, Spin CLI, Cloudflare Workers Cron/Queues) drives console commands, queue ticks, and scheduled tasks over four reserved routes mounted before user routes.

User applications **must not** register routes under `/__laravel/*`.

### 2.1 `POST /__laravel/console`

Executes a registered Laravel console command (`migrate`, `db:seed`, `route:list`, custom commands) inside the guest.

- **Auth:** Signed (Section 3).
- **Request body (`application/json`):**
  ```json
  {
    "argv": ["migrate", "--force"],
    "env": { "APP_ENV": "production" },
    "ansi": false
  }
  ```
- **Response (`200 OK`, `application/x-ndjson` streamed or buffered):**
  Newline-delimited JSON frames:
  ```json
  {"stream":"stdout","data":"Migrating: 2026_01_01_000000_create_users_table\n"}
  {"stream":"stderr","data":""}
  {"exit_code":0}
  ```
- **Errors:** `401 Unauthorized` (missing/invalid signature), `400 Bad Request` (malformed JSON), `404 Not Found` (if console bridge is disabled in config).

### 2.2 `POST /__laravel/queue/work`

Runs one bounded queue worker tick and returns before the platform's request timeout.

- **Auth:** Signed (Section 3).
- **Request body (`application/json`):**
  ```json
  {
    "connection": "database",
    "queues": ["default"],
    "max_jobs": 10,
    "max_time_ms": 20000
  }
  ```
  All fields are optional and fall back to app defaults (`max_jobs = 10`, `max_time_ms = 20000`).
- **Response (`200 OK`, `application/json`):**
  ```json
  {
    "processed": 3,
    "failed": 0,
    "remaining_hint": true,
    "elapsed_ms": 142
  }
  ```

### 2.3 `POST /__laravel/schedule/run`

Evaluates due scheduled tasks for the current minute and executes them with overlap locks.

- **Auth:** Signed (Section 3).
- **Request body (`application/json`, optional):**
  ```json
  {
    "now_unix_ms": 1796268000000
  }
  ```
  If omitted, the guest uses `Clock::now_unix_millis()`.
- **Response (`200 OK`, `application/json`):**
  ```json
  {
    "due": 2,
    "ran": 2,
    "skipped_locked": 0,
    "failed": 0,
    "elapsed_ms": 35
  }
  ```

### 2.4 `GET /__laravel/health`

Liveness/readiness endpoint for hosts, containers, Lambda Web Adapter, Cloud Run, and Azure Functions.

- **Auth:** Unsigned by default (no sensitive data returned). Hosts may restrict it at the reverse proxy.
- **Response (`200 OK`, `application/json`):**
  ```json
  {
    "status": "ok",
    "runtime": "wasi"
  }
  ```
  `runtime` is one of `"native"`, `"wasi"`, or `"workers"`.

---

## 3. Reserved Route Signing Scheme

All `POST /__laravel/*` endpoints **must** be authenticated with HMAC-SHA256. Unsigned or improperly signed requests return `401 Unauthorized` with an empty body and do not touch application state.

### 3.1 Key Derivation

1. If `LARAVEL_WASI_INTERNAL_KEY` is set in `Variables`, decode it (`base64:` prefix supported, otherwise UTF-8 bytes) as the signing key `K_raw`.
2. Otherwise, derive `K_raw` from `APP_KEY` via:
   ```text
   K = HMAC-SHA256(key = decode(APP_KEY), msg = "laravel-wasi:internal-route:v1")
   ```
3. If neither key is configured, all signed reserved routes fail closed with `503 Service Unavailable`.

### 3.2 Headers

Every signed request includes:

| Header | Format | Description |
|---|---|---|
| `X-Laravel-Wasi-Timestamp` | Decimal Unix seconds (UTC) | Time the host signed the request |
| `X-Laravel-Wasi-Nonce` | 16–32 byte hex or URL-safe base64 | Random per-request nonce |
| `X-Laravel-Wasi-Signature` | `v1=<lowercase-hex>` | HMAC-SHA256 digest |

### 3.3 Canonical String & Verification

```text
body_sha256 = lowercase_hex(SHA-256(raw_request_body))
canonical   = METHOD + "\n"
            + PATH + "\n"
            + TIMESTAMP + "\n"
            + NONCE + "\n"
            + body_sha256
signature   = "v1=" + lowercase_hex(HMAC-SHA256(K, canonical))
```

Verification rules (in order):

1. Require all three headers; reject with `401` if any is missing or malformed.
2. Check `abs(now_unix_seconds - timestamp) <= 60` (60-second replay window); reject with `401` if outside the window.
3. Compute `expected` and compare with `X-Laravel-Wasi-Signature` using constant-time equality (`subtle::ConstantTimeEq`); reject with `401` on mismatch.
4. When a `Kv` store is available, hosts/guests may additionally record `(nonce, ttl = 120s)` to reject replays within the 60-second window.

### 3.4 Platform Trigger Mapping

| Platform | How reserved routes are invoked |
|---|---|
| `laravel-wasi` host (`host-triggers`) | Internal HTTP dispatch signed with the app's key; never exposed on the public listener unless explicitly enabled |
| Spin | `laravel-wasi` CLI signs requests to local `spin up`; production cron/queue uses external scheduler calling signed endpoint |
| Cloudflare Workers | `#[event(scheduled)]` calls the schedule runner directly in-process; `#[event(queue)]` dispatches queue jobs directly; HTTP access to `/__laravel/*` remains gated by HMAC |
