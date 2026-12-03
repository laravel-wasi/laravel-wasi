#!/usr/bin/env bash
# Runs the laravel_rt suite on wasm32-wasip2 under Wasmtime.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ -x "${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}/wasmtime" ]]; then
    wasmtime="${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}/wasmtime"
else
    wasmtime="$(command -v wasmtime)" || { echo "wasmtime not found; run scripts/install-wasmtime.sh" >&2; exit 1; }
fi

cd "${ROOT_DIR}/framework"
RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_WASM32_WASIP2_RUNNER="${wasmtime} run" \
    cargo test -p laravel-wasi-rt --target wasm32-wasip2 --no-default-features --features runtime-wasi --test conformance
