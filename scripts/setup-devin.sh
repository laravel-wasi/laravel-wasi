#!/usr/bin/env bash
# Installs the complete Linux development toolchain used by this repository's Devin environment.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT_DIR}"

if ! command -v rustup >/dev/null; then
    echo "rustup is required: https://rustup.rs" >&2
    exit 1
fi
if ! command -v node >/dev/null || ! command -v npm >/dev/null || ! command -v npx >/dev/null; then
    echo "Node.js with npm/npx is required for Wrangler/workerd and the starter frontend" >&2
    exit 1
fi

rustup toolchain install --no-self-update
rustup target add wasm32-wasip2 wasm32-unknown-unknown

WASI_SDK_PATH="${ROOT_DIR}/.wasi-sdk" ./scripts/install-wasi-sdk.sh
WASMTIME_HOME="${ROOT_DIR}/.wasmtime" ./scripts/install-wasmtime.sh
SPIN_HOME="${ROOT_DIR}/.spin" ./scripts/install-spin.sh

mkdir -p "${HOME}/.local/bin"
ln -sf "${ROOT_DIR}/.wasmtime/wasmtime" "${HOME}/.local/bin/wasmtime"
ln -sf "${ROOT_DIR}/.spin/spin" "${HOME}/.local/bin/spin"

if ! worker-build --version 2>/dev/null | grep -q '^0\.9\.0'; then
    cargo install worker-build --version 0.9.0 --locked --force
fi

(cd starter && npm install --no-package-lock)

if ! command -v sqlite3 >/dev/null; then
    if command -v apt-get >/dev/null && command -v sudo >/dev/null; then
        export DEBIAN_FRONTEND=noninteractive
        sudo apt-get update -qq
        sudo apt-get install -y sqlite3
    else
        echo "sqlite3 is required for the framework integration tests" >&2
        exit 1
    fi
fi

echo "Devin development environment is ready."
echo "  rust:      $(rustc --version)"
echo "  wasi-sdk:  ${ROOT_DIR}/.wasi-sdk/bin/clang"
echo "  wasmtime:  $(wasmtime --version)"
echo "  spin:      $(spin --version)"
echo "  worker-build: $(worker-build --version | head -n 1)"
echo "  npm:       $(npm --version)"
echo "  sqlite3:   $(sqlite3 --version | cut -d' ' -f1)"
