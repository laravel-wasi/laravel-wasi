#!/usr/bin/env bash
# Installs Wasmtime 51.0.0 into $WASMTIME_HOME (default: .wasmtime), verifying the archive's SHA-256.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}"
VERSION="51.0.0"

if [[ -x "${DEST}/wasmtime" ]]; then
    echo "wasmtime already present at ${DEST}"
    exit 0
fi

case "$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)" in
    linux-x86_64) triple="x86_64-linux" sha256="a18020674fac4107f329bc9ed720ea9c88e4b30a61e8a527787bcce051123d32" ;;
    *) echo "Unsupported platform: $(uname -s)-$(uname -m); install Wasmtime ${VERSION} yourself and put it on PATH" >&2; exit 1 ;;
esac

archive="$(mktemp)"
trap 'rm -f "${archive}"' EXIT
url="https://github.com/bytecodealliance/wasmtime/releases/download/v${VERSION}/wasmtime-v${VERSION}-${triple}.tar.xz"

echo "Installing Wasmtime ${VERSION} into ${DEST}..."
curl -fsSL "${url}" -o "${archive}"
actual="$(sha256sum "${archive}" | cut -d' ' -f1)"
if [[ "${actual}" != "${sha256}" ]]; then
    echo "wasmtime checksum mismatch: expected ${sha256}, got ${actual}" >&2
    exit 1
fi
mkdir -p "${DEST}"
tar -xJf "${archive}" --strip-components=1 -C "${DEST}"
