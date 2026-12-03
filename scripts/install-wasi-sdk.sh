#!/usr/bin/env bash
# Installs wasi-sdk 25 into $WASI_SDK_PATH (default: .wasi-sdk), verifying the archive's SHA-256.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
VERSION="25"

if [[ -x "${DEST}/bin/clang" ]]; then
    echo "wasi-sdk already present at ${DEST}"
    exit 0
fi

case "$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)" in
    linux-x86_64) triple="x86_64-linux" sha256="52640dde13599bf127a95499e61d6d640256119456d1af8897ab6725bcf3d89c" ;;
    linux-aarch64) triple="arm64-linux" sha256="47fccad8b2498f2239e05e1115c3ffc652bf37e7de2f88fb64b2d663c976ce2d" ;;
    darwin-arm64) triple="arm64-macos" sha256="e1e529ea226b1db0b430327809deae9246b580fa3cae32d31c82dfe770233587" ;;
    darwin-x86_64) triple="x86_64-macos" sha256="55e3ff3fee1a15678a16eeccba0129276c9f6be481bc9c283e7f9f65bf055c11" ;;
    *) echo "Unsupported platform: $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac

archive="$(mktemp)"
trap 'rm -f "${archive}"' EXIT
url="https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-${VERSION}/wasi-sdk-${VERSION}.0-${triple}.tar.gz"

echo "Installing wasi-sdk ${VERSION} into ${DEST}..."
curl -fsSL "${url}" -o "${archive}"
if command -v sha256sum >/dev/null; then
    actual="$(sha256sum "${archive}" | cut -d' ' -f1)"
else
    actual="$(shasum -a 256 "${archive}" | cut -d' ' -f1)"
fi
if [[ "${actual}" != "${sha256}" ]]; then
    echo "wasi-sdk checksum mismatch: expected ${sha256}, got ${actual}" >&2
    exit 1
fi
mkdir -p "${DEST}"
tar -xzf "${archive}" --strip-components=1 -C "${DEST}"
