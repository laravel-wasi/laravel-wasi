#!/usr/bin/env bash
# Installs Spin 4.3.0 into $SPIN_HOME (default: .spin), verifying the archive's SHA-256.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="${SPIN_HOME:-${ROOT_DIR}/.spin}"
VERSION="4.3.0"

if [[ -x "${DEST}/spin" ]]; then
    echo "spin already present at ${DEST}"
    exit 0
fi

case "$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)" in
    linux-x86_64) platform="linux-amd64" sha256="3fa861347fa3da44f4350d937a8e3d3749b5a3309717104f858ea5c627db5ac7" ;;
    *) echo "Unsupported platform: $(uname -s)-$(uname -m); install Spin ${VERSION} yourself and put it on PATH" >&2; exit 1 ;;
esac

archive="$(mktemp)"
trap 'rm -f "${archive}"' EXIT
url="https://github.com/spinframework/spin/releases/download/v${VERSION}/spin-v${VERSION}-${platform}.tar.gz"

echo "Installing Spin ${VERSION} into ${DEST}..."
curl -fsSL "${url}" -o "${archive}"
actual="$(sha256sum "${archive}" | cut -d' ' -f1)"
if [[ "${actual}" != "${sha256}" ]]; then
    echo "spin checksum mismatch: expected ${sha256}, got ${actual}" >&2
    exit 1
fi
mkdir -p "${DEST}"
tar -xzf "${archive}" -C "${DEST}" spin
