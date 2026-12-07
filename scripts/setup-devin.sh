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

WASI_SDK_DIR="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
WASMTIME_DIR="${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}"
SPIN_DIR="${SPIN_HOME:-${ROOT_DIR}/.spin}"

WASI_SDK_PATH="${WASI_SDK_DIR}" ./scripts/install-wasi-sdk.sh
WASMTIME_HOME="${WASMTIME_DIR}" ./scripts/install-wasmtime.sh
SPIN_HOME="${SPIN_DIR}" ./scripts/install-spin.sh

mkdir -p "${HOME}/.local/bin"
link_runtime() {
    local target="$1"
    local link="$2"
    if [[ -L "${link}" ]]; then
        if [[ "$(readlink "${link}")" == "${target}" ]]; then
            return 0
        fi
        echo "Preserving existing ${link} symlink ($(readlink "${link}")); using ${target} directly" >&2
    elif [[ -e "${link}" ]]; then
        echo "Preserving existing ${link}; using ${target} directly" >&2
    else
        ln -s "${target}" "${link}"
    fi
}
link_runtime "${WASMTIME_DIR}/wasmtime" "${HOME}/.local/bin/wasmtime"
link_runtime "${SPIN_DIR}/spin" "${HOME}/.local/bin/spin"

if ! worker-build --version 2>/dev/null | grep -q '^0\.9\.0'; then
    cargo install worker-build --version 0.9.0 --locked --force
fi

(cd starter && npm install)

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
echo "  wasi-sdk:  ${WASI_SDK_DIR}/bin/clang"
echo "  wasmtime:  $("${WASMTIME_DIR}/wasmtime" --version)"
echo "  spin:      $("${SPIN_DIR}/spin" --version)"
echo "  worker-build: $(worker-build --version | head -n 1)"
echo "  npm:       $(npm --version)"
echo "  sqlite3:   $(sqlite3 --version | cut -d' ' -f1)"
