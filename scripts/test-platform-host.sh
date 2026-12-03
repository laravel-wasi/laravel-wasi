#!/usr/bin/env bash
# Runs the platform adapter contract suite, built for Spin, under the laravel-wasi host: the same
# component, against the host's SQLite, key-value and variables providers.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
PORT="${PORT:-8794}"

cargo build --locked --release -p laravel-wasi-host-core --manifest-path "${ROOT_DIR}/Cargo.toml"
host="$(cargo metadata --format-version 1 --no-deps --manifest-path "${ROOT_DIR}/Cargo.toml" \
    | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')/release/laravel-wasi-host"

cd "${ROOT_DIR}/crates/platform/tests/spin"
CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang" AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar" \
    RUSTFLAGS="--cfg tokio_unstable" cargo build --locked --release --target wasm32-wasip2

work="$(mktemp -d)"
log="${work}/host.log"
report="${work}/report.txt"
cat >"${work}/laravel.toml" <<TOML
[app]
name = "laravel-wasi-platform-host"
component = "$(pwd)/target/wasm32-wasip2/release/laravel-wasi-platform-spin.wasm"

[database.default]
driver = "sqlite"

[kv.default]

[variables]
APP_NAME = "laravel-wasi"
TOML

"${host}" --manifest "${work}/laravel.toml" --listen "127.0.0.1:${PORT}" >"${log}" 2>&1 &
server=$!
trap 'kill "${server}" 2>/dev/null || true; rm -rf "${work}"' EXIT

status="000"
for _ in $(seq 1 60); do
    if ! kill -0 "${server}" 2>/dev/null; then
        cat "${log}" >&2
        echo "the host exited before serving" >&2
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
    echo "the contract suite failed under the laravel-wasi host (HTTP ${status})" >&2
    exit 1
fi

# A second run finds the data the first left in the same files, as a restarted host would.
status="$(curl -s -o "${report}" -w '%{http_code}' "http://127.0.0.1:${PORT}/")"
[[ "${status}" == "200" ]] || { cat "${report}"; echo "the second run failed (HTTP ${status})" >&2; exit 1; }
ls "${work}/.laravel/database/default.sqlite" "${work}/.laravel/kv/default.sqlite" >/dev/null
echo "ok   the suite passes again on the same files"
