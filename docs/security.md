# Security Review (G2)

This document records the G2 security audit of `laravel-wasi` across its five v1 security boundaries: cookies, CSRF, reserved-route signing, outbound allow-lists, and host resource limits.

## 1. Cookies & Sessions

- **Encryption & integrity:** Session cookies are encrypted with AES-256-GCM using `APP_KEY` and bound to their cookie name prefix (`decrypt_value`), preventing cross-cookie substitution attacks.
- **Attributes:** Session cookies default to `HttpOnly` and `SameSite=Lax`. The `XSRF-TOKEN` cookie is intentionally readable by JavaScript (`HttpOnly=false`) so SPA/Inertia clients can echo it in `X-XSRF-TOKEN`.
- **Production defaults:** `starter/laravel.toml` defaults `APP_ENV=production` and `APP_DEBUG=false` so stack traces and debug pages are disabled unless explicitly opted in.
- **Operator checklist:** Set `SESSION_SECURE_COOKIE=true` behind HTTPS termination, rotate `APP_KEY` via secret stores (`wrangler secret put APP_KEY`, Spin runtime variables, or systemd `EnvironmentFile`), and never commit secrets in `laravel.toml`.

## 2. CSRF Protection

- **Middleware:** `PreventRequestForgery` runs on all state-changing `web` routes (`POST`, `PUT`, `PATCH`, `DELETE`), validating `Origin` / `Sec-Fetch-Site` or matching the session CSRF token against `_token`, `X-CSRF-TOKEN`, or the decrypted `X-XSRF-TOKEN` header.
- **Failure mode:** Missing or mismatched tokens return `403` (`X-CSRF-Error: token-mismatch`) before controller execution.
- **Cross-runtime verification:** Covered by `tests/wasi-app` (`403` without token, `200` with `X-XSRF-TOKEN`) across `wasmtime serve`, Spin, and `workerd`.

## 3. Reserved-Route Signing (`/__laravel/*`)

All `POST /__laravel/{console,queue/work,schedule/run}` routes are authenticated in `framework/src/foundation/bridge.rs` before JSON body parsing:

- **Key derivation:** Uses `LARAVEL_WASI_INTERNAL_KEY` (minimum 32 decoded bytes) when set; otherwise derives a domain-separated key `HMAC-SHA256(APP_KEY, "laravel-wasi:internal-route:v1")`. Fails closed with `503 Service Unavailable` if neither key is configured.
- **Canonical request:** Signs `METHOD`, exact request target (path + raw query), Unix timestamp, random 16–32 byte nonce, and `SHA-256(raw_body)`.
- **Verification order:** Header format validation → `abs(now - timestamp) <= 60s` window check → constant-time HMAC-SHA256 verification → atomic single-use nonce insertion into `laravel_internal_nonces` (120s retention; expired rows pruned on each request). Fails closed with `503` if no default database is available to record the nonce.
- **Disabling routes:** Operators can independently disable HTTP access with `LARAVEL_WASI_CONSOLE=false`, `LARAVEL_WASI_QUEUE_WORK=false`, or `LARAVEL_WASI_SCHEDULE_RUN=false`.

## 4. Outbound Allow-List

- **Default deny:** `laravel-wasi-host` disables outbound TCP, UDP, DNS, and `wasi:http` unless `--network` is explicitly passed or `[outbound].allowed_hosts` entries are declared in `laravel.toml`.
- **Host enforcement (`host/core/src/outbound.rs`):**
  - `Reach::resolve` only resolves hostnames matching `[outbound].allowed_hosts` and records the resolved canonical IPs + allowed ports for that instance.
  - `Reach::allows` permits `TcpConnect` only to allow-listed literal IPs or IPs resolved for that instance on the allow-listed port, and permits `TcpBind` only for ephemeral `0.0.0.0:0` / `[::]:0` client connects.
  - `Reach::allows_request` validates `wasi:http` scheme (`http`/`https`), normalized hostname, and port before dispatching `default_send_request`.
  - UDP sockets remain disabled unless `--network` is set.
- **Packager enforcement (`cli/src/package.rs`):**
  - **Fixed in G2:** `spin_outbound_host` now normalizes `http`, `https`, and `udp` schemes to lowercase (matching `tcp`) so mixed-case manifest entries like `UDP://...` or `HTTPS://...` are not rejected by Spin's case-sensitive scheme matching.
  - **Known Spin limitation:** Spin checks local ephemeral UDP binds separately from destination `udp://host:port` rules; operators needing outbound UDP under Spin must review Spin's UDP socket policy for their Spin version.

## 5. Host Resource Limits & Header Hardening

Enforced in `host/core/src/lib.rs`:

- **Memory ceiling:** Wasmtime `StoreLimitsBuilder::memory_size(limits.memory)` caps linear memory per instance.
- **Execution timeout:** Wasmtime epoch interruption (`epoch_deadline_trap`) terminates runaway guests at `limits.request`; the same deadline covers asset reads, body reads, and response streaming.
- **Fixed in G2 (Concurrency permit wait bound):** Waiting for a concurrency permit (`state.permits.acquire_owned()`) is now wrapped in `tokio::time::timeout_at(deadline, ...)` so saturated hosts return `504 Gateway Timeout` promptly at `limits.request` instead of queuing requests indefinitely.
- **Request body cap:** Requests exceeding `limits.max_body` are rejected with `413 Payload Too Large` before invoking the guest.
- **Client address spoofing:** `host/core/src/lib.rs` unconditionally overwrites `x-laravel-wasi-client-addr` with the actual TCP peer address via `HeaderMap::insert`, preventing client header spoofing.
- **Instance recycling:** `limits.requests_per_instance` caps total requests served by a single Wasmtime instance before retiring it.
