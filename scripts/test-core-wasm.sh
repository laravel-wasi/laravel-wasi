#!/usr/bin/env bash
# `laravel-rust-core` on WebAssembly: its unit tests under Wasmtime, and clippy on both wasm targets.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
if [[ -x "${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}/wasmtime" ]]; then
    wasmtime="${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}/wasmtime"
else
    wasmtime="$(command -v wasmtime)" || { echo "wasmtime not found; run scripts/install-wasmtime.sh" >&2; exit 1; }
fi

cd "${ROOT_DIR}/framework"

export CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang"
export AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar"
wasi=(-p laravel-rust-core --target wasm32-wasip2 --no-default-features --features runtime-wasi)

RUSTFLAGS="--cfg tokio_unstable" CARGO_TARGET_WASM32_WASIP2_RUNNER="${wasmtime} run" \
    cargo test "${wasi[@]}" --lib --test discovery
RUSTFLAGS="--cfg tokio_unstable" cargo clippy "${wasi[@]}" --all-targets -- -D warnings
RUSTFLAGS='--cfg getrandom_backend="wasm_js"' cargo clippy -p laravel-rust-core \
    --target wasm32-unknown-unknown --no-default-features --features runtime-workers -- -D warnings
