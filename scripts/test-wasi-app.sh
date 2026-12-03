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

log="$(mktemp)"
server=""
trap 'kill "${server}" 2>/dev/null || true; rm -f "${log}"' EXIT

fail() {
    cat "${log}" >&2
    echo "FAILED under ${host}: $*" >&2
    exit 1
}

# `expect <what> <expected> curl-arguments...`: the response body must be exactly `<expected>`.
expect() {
    local what="$1" expected="$2" actual
    shift 2
    actual="$(curl -s --max-time 20 "$@")" || fail "${what}: no response"
    [[ "${actual}" == "${expected}" ]] || fail "${what}: expected \`${expected}\`, got \`${actual:0:300}\`"
    echo "ok   ${what}"
}

# `expect_match <what> <regex> curl-arguments...`
expect_match() {
    local what="$1" pattern="$2" actual
    shift 2
    actual="$(curl -s --max-time 20 "$@")" || fail "${what}: no response"
    [[ "${actual}" =~ ${pattern} ]] || fail "${what}: expected to match \`${pattern}\`, got \`${actual:0:300}\`"
    echo "ok   ${what}"
}

run_under() {
    host="$1"
    local client_ip="$2"
    shift 2
    echo "== ${host}"
    "$@" >"${log}" 2>&1 &
    server=$!

    local ready=""
    for _ in $(seq 1 120); do
        kill -0 "${server}" 2>/dev/null || fail "the host exited before serving"
        if curl -s -o /dev/null --max-time 20 "${BASE}/"; then
            ready=1
            break
        fi
        sleep 1
    done
    [[ -n "${ready}" ]] || fail "the host never answered"

    expect "a route answers" "Hello from Laravel on WASI" "${BASE}/"
    expect "the application boots once in an instance" "boots=1 requests=1" "${BASE}/instance"
    expect "the request body reaches the handler" "hello body" -X POST -d "hello body" "${BASE}/echo"
    expect "a handler waits on a Tokio timer" "slept" "${BASE}/sleep"
    expect "the status of an unmatched request is 404" "404" -o /dev/null -w '%{http_code}' "${BASE}/missing"

    # The client's address, where the host reports one, and never the header it came in.
    expect "the scheme, the host and the client's address" \
        "ip=${client_ip} secure=false url=http://localhost:${PORT}/api/client forwarded=false" "${BASE}/client"
    expect_match "a client can't choose its own address" "^ip=${client_ip} " \
        -H "spin-client-addr: 203.0.113.9:1" "${BASE}/client"

    # Four chunks, each after a 200 ms Tokio timer that fires once the handler has returned.
    local stream seconds
    stream="$(curl -sN --max-time 20 -w '%{time_total}' "${BASE}/stream")" || fail "the stream: no response"
    seconds="${stream##*$'\n'}"
    [[ "${stream%$'\n'*}" == $'chunk 0\nchunk 1\nchunk 2\nchunk 3' ]] || fail "the stream: got \`${stream:0:300}\`"
    awk -v s="${seconds}" 'BEGIN { exit !(s >= 0.8 && s < 10) }' || fail "the stream took ${seconds}s, not about 0.8s"
    echo "ok   a streamed response waits on Tokio timers between chunks (${seconds}s)"

    kill "${server}" 2>/dev/null || true
    wait "${server}" 2>/dev/null || true
}

# `wasmtime serve` reports no client address; Spin reports the peer's.
run_under "wasmtime serve" "0.0.0.0" "${wasmtime}" serve --addr "127.0.0.1:${PORT}" -Scli "${component}"
run_under "spin" "127.0.0.1" "${spin}" up --listen "127.0.0.1:${PORT}"
