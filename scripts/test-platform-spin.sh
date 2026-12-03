#!/usr/bin/env bash
# Builds the platform adapter contract suite as a wasi:http component and runs it under Spin,
# against Spin's SQLite, key-value and variables providers.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
SPIN_HOME="${SPIN_HOME:-${ROOT_DIR}/.spin}"
PORT="${PORT:-8793}"

if [[ -x "${SPIN_HOME}/spin" ]]; then
    spin="${SPIN_HOME}/spin"
else
    spin="$(command -v spin)" || { echo "spin not found; run scripts/install-spin.sh" >&2; exit 1; }
fi

cd "${ROOT_DIR}/framework/crates/platform/tests/spin"

CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang" AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar" \
    RUSTFLAGS="--cfg tokio_unstable" cargo build --locked --release --target wasm32-wasip2

log="$(mktemp)"
report="$(mktemp)"
"${spin}" up --listen "127.0.0.1:${PORT}" >"${log}" 2>&1 &
server=$!
trap 'kill "${server}" 2>/dev/null || true; rm -f "${log}" "${report}"' EXIT

status="000"
for _ in $(seq 1 60); do
    if ! kill -0 "${server}" 2>/dev/null; then
        cat "${log}" >&2
        echo "spin exited before serving" >&2
        exit 1
    fi
    if status="$(curl -s -o "${report}" -w '%{http_code}' "http://127.0.0.1:${PORT}/")" \
        && [[ "${status}" != "000" ]]; then
        break
    fi
    sleep 1
done

cat "${report}"
if [[ "${status}" != "200" ]]; then
    cat "${log}" >&2
    echo "the contract suite failed under Spin (HTTP ${status})" >&2
    exit 1
fi
