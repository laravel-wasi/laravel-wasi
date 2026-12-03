#!/usr/bin/env bash
# Builds `tests/wasi-app`, an application behind `laravel::main!`, as one wasi:http component, and
# checks what it answers under `wasmtime serve` and under Spin.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
PORT="${PORT:-8793}"
# The application trusts the host in `APP_URL`, which is `localhost` by default.
BASE="http://localhost:${PORT}/api"

find_tool() {
    local name="$1" home="$2"
    if [[ -x "${home}/${name}" ]]; then
        echo "${home}/${name}"
    else
        command -v "${name}" || { echo "${name} not found; run scripts/install-${name}.sh" >&2; exit 1; }
    fi
}
wasmtime="$(find_tool wasmtime "${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}")"
spin="$(find_tool spin "${SPIN_HOME:-${ROOT_DIR}/.spin}")"

cd "${ROOT_DIR}/tests/wasi-app"
component="target/wasm32-wasip2/release/laravel-wasi-app.wasm"

CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang" AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar" \
    RUSTFLAGS="--cfg tokio_unstable" cargo build --locked --release --target wasm32-wasip2

# shellcheck source=scripts/lib/app-checks.sh
source "${ROOT_DIR}/scripts/lib/app-checks.sh"
# shellcheck source=scripts/lib/postgres.sh
source "${ROOT_DIR}/scripts/lib/postgres.sh"
# `spin.toml` grants the component the one address the server is started on.
unset LARAVEL_TEST_POSTGRES_URL
start_postgres
trap 'kill "${server}" 2>/dev/null || true; rm -f "${log}"; stop_postgres' EXIT

# The guest opens the connection to PostgreSQL itself, over the sockets its host grants it.
host_checks() {
    expect "a transaction on PostgreSQL, over TLS" "sum=42 encrypted=true" "${BASE}/db"
    expect "a second request in the instance finds the connection usable" "sum=42 encrypted=true" "${BASE}/db"
    # The server's certificate is self-signed.
    expect_match "a certificate nothing vouches for is refused" 'invalid peer certificate' \
        -H "Accept: application/json" "${BASE}/db/verified"
}

# `wasmtime serve` reports no client address; Spin reports the peer's. A task a handler leaves behind
# only advances while a request is being served, so when it finishes isn't checked.
# A test key: the `web` group encrypts its cookies. Spin's is in `spin.toml`, with the same database.
run_under "wasmtime serve" "0.0.0.0" "" "${wasmtime}" serve --addr "127.0.0.1:${PORT}" -Scli \
    -Sinherit-network -Sallow-ip-name-lookup \
    --env "APP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" --env "APP_DEBUG=true" \
    --env "DATABASE_URL=${LARAVEL_TEST_POSTGRES_URL}?sslmode=require" "${component}"
run_under "spin" "127.0.0.1" "" "${spin}" up --listen "127.0.0.1:${PORT}"
