#!/usr/bin/env bash
# Builds `tests/workers-app`, the application of `tests/wasi-app` behind `laravel::main!`, as a
# Cloudflare Worker, and checks what it answers in workerd (wrangler's local runtime).
# Needs `worker-build` (cargo install worker-build) and either `npx` or `bun`.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WRANGLER_VERSION="4.170.0"
PORT="${PORT:-8795}"
# The application trusts the host in `APP_URL`, which is `localhost` by default.
BASE="http://localhost:${PORT}/api"

if command -v npx >/dev/null; then
    runner=(npx --yes)
else
    runner=(bun x)
fi

cd "${ROOT_DIR}/tests/workers-app"
worker-build --release

# shellcheck source=scripts/lib/app-checks.sh
source "${ROOT_DIR}/scripts/lib/app-checks.sh"

host_checks() {
    # The console bridge is mounted on a Worker too, and a Worker has no database to record a nonce in yet.
    expect "an unsigned request to the console bridge is refused" "401" -o /dev/null -w '%{http_code}' \
        -H "Content-Type: application/json" -d '{"argv":["route:list"]}' "http://localhost:${PORT}/__laravel/console"
    expect "a handler awaits a binding, whose future isn't Send" "stored in KV" "${BASE}/binding"
    expect "the Worker's variables are the application's environment" "Laravel on Workers" "${BASE}/name"
    # Cloudflare's assets answer for a file in `public`, before the Worker is asked.
    expect_match "the script the welcome page names is served as a static asset" "Stands in for a Vite build" \
        "http://localhost:${PORT}/build/assets/app-4f1c2a9b.js"
    # workerd keeps the isolate, and with it the application, from one request to the next.
    expect "the application is booted once for every request" "boots=1 requests=2" "${BASE}/instance"
}

# wrangler listens on IPv4 only, so `localhost` is never `::1`.
# workerd reports the peer's address, and the request waits for the task its handler left behind.
run_under "workerd" "127.0.0.1" detached "${runner[@]}" "wrangler@${WRANGLER_VERSION}" dev --local --ip 127.0.0.1 --port "${PORT}"
