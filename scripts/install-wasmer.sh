#!/usr/bin/env bash
# Installs Wasmer 7.6.0 into $WASMER_HOME (default: .wasmer), verifying the archive's SHA-256.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="${WASMER_HOME:-${ROOT_DIR}/.wasmer}"
VERSION="7.6.0"

if [[ -x "${DEST}/bin/wasmer" ]]; then
    echo "wasmer already present at ${DEST}"
    exit 0
fi

case "$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)" in
    linux-x86_64) platform="linux-amd64" sha256="82f7efcd2af16a79498d2edde4ea1b6588440c88e7ec82560feea92f6fd5c417" ;;
    *) echo "Unsupported platform: $(uname -s)-$(uname -m); install Wasmer ${VERSION} yourself and put it on PATH" >&2; exit 1 ;;
esac

archive="$(mktemp)"
trap 'rm -f "${archive}"' EXIT
url="https://github.com/wasmerio/wasmer/releases/download/v${VERSION}/wasmer-${platform}.tar.gz"

echo "Installing Wasmer ${VERSION} into ${DEST}..."
curl -fsSL "${url}" -o "${archive}"
actual="$(sha256sum "${archive}" | cut -d' ' -f1)"
if [[ "${actual}" != "${sha256}" ]]; then
    echo "wasmer checksum mismatch: expected ${sha256}, got ${actual}" >&2
    exit 1
fi
mkdir -p "${DEST}"
tar -xzf "${archive}" -C "${DEST}"
