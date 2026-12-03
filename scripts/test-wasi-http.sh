#!/usr/bin/env bash
# Builds the suites as one wasi:http component and runs that same file under `wasmtime serve` and
# under Spin, printing each report.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
PORT="${PORT:-8792}"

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

cd "${ROOT_DIR}/framework/crates/rt/tests/wasi-http"
component="target/wasm32-wasip2/release/laravel-wasi-rt-wasi-http.wasm"

CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang" AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar" \
    RUSTFLAGS="--cfg tokio_unstable" cargo build --locked --release --target wasm32-wasip2

log="$(mktemp)"
report="$(mktemp)"
server=""
trap 'kill "${server}" 2>/dev/null || true; rm -f "${log}" "${report}"' EXIT

# Starts a host, waits for it to answer, and fails unless the suites answer 200.
run_under() {
    local host="$1"
    shift
    echo "== ${host}"
    "$@" >"${log}" 2>&1 &
    server=$!

    local status="000"
    for _ in $(seq 1 60); do
        if ! kill -0 "${server}" 2>/dev/null; then
            cat "${log}" >&2
            echo "${host} exited before serving" >&2
            exit 1
        fi
        if status="$(curl -s -o "${report}" -w '%{http_code}' "http://127.0.0.1:${PORT}/")" \
            && [[ "${status}" != "000" ]]; then
            break
        fi
        sleep 1
    done
    kill "${server}" 2>/dev/null || true
    wait "${server}" 2>/dev/null || true

    cat "${report}"
    if [[ "${status}" != "200" ]]; then
        cat "${log}" >&2
        echo "the suites failed under ${host} (HTTP ${status})" >&2
        exit 1
    fi
}

run_under "wasmtime serve" "${wasmtime}" serve --addr "127.0.0.1:${PORT}" -Scli "${component}"
run_under "spin" "${spin}" up --listen "127.0.0.1:${PORT}"
