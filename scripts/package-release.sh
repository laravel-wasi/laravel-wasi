#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

VERSION=""
TARGET=""
OUT_DIR=""
SKIP_SHIM=0

usage() {
  cat <<'EOF'
Usage: scripts/package-release.sh --version <semver> --target <triple> [--out-dir <dir>] [--skip-shim]

Builds and packages laravel-wasi release archives and SHA256SUMS.txt for the given target triple.
On Linux targets, also builds and packages containerd-shim-laravel-v1 unless --skip-shim is passed.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      VERSION="${2:-}"
      shift 2
      ;;
    --target)
      TARGET="${2:-}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:-}"
      shift 2
      ;;
    --skip-shim)
      SKIP_SHIM=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -z "$VERSION" ]]; then
  VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1)"
fi
if [[ -z "$TARGET" ]]; then
  TARGET="$(rustc -vV | sed -n 's/^host: //p')"
fi
if [[ -z "$OUT_DIR" ]]; then
  OUT_DIR="$ROOT/dist/release/$VERSION"
fi

if [[ -z "$VERSION" || -z "$TARGET" ]]; then
  echo "error: could not determine --version or --target" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT

echo "==> Building workspace release binaries for $TARGET (v$VERSION)"
cargo build \
  --manifest-path "$ROOT/Cargo.toml" \
  --release \
  --locked \
  --target "$TARGET" \
  -p laravel-wasi-cli --bin laravel-wasi \
  -p laravel-wasi-host-core --bin laravel-wasi-host \
  -p laravel-wasi-server --bin laravel-wasi-server

BIN_DIR="$ROOT/target/$TARGET/release"
BINS=(laravel-wasi laravel-wasi-host laravel-wasi-server)

STAGE="$WORK_DIR/laravel-wasi-v${VERSION}-${TARGET}"
mkdir -p "$STAGE"

for bin in "${BINS[@]}"; do
  src="$BIN_DIR/$bin"
  if [[ ! -f "$src" ]]; then
    echo "error: expected binary missing: $src" >&2
    exit 1
  fi
  cp "$src" "$STAGE/$bin"
  if command -v strip >/dev/null 2>&1; then
    strip "$STAGE/$bin" 2>/dev/null || true
  fi
  chmod 0755 "$STAGE/$bin"
done

# Smoke-check binaries when running on the matching host triple.
HOST_TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
if [[ "$TARGET" == "$HOST_TRIPLE" ]]; then
  echo "==> Running binary smoke checks on $HOST_TRIPLE"
  "$STAGE/laravel-wasi" --help >/dev/null
  "$STAGE/laravel-wasi" --version >/dev/null
  "$STAGE/laravel-wasi-host" --help >/dev/null
  "$STAGE/laravel-wasi-host" --version >/dev/null
  "$STAGE/laravel-wasi-server" --help >/dev/null
  "$STAGE/laravel-wasi-server" --version >/dev/null
fi

cp "$ROOT/README.md" "$STAGE/README.md"
cp "$ROOT/LICENSE.md" "$STAGE/LICENSE.md"
cp "$ROOT/CHANGELOG.md" "$STAGE/CHANGELOG.md"

MAIN_ARCHIVE="laravel-wasi-v${VERSION}-${TARGET}.tar.gz"
tar -C "$WORK_DIR" -czf "$OUT_DIR/$MAIN_ARCHIVE" "laravel-wasi-v${VERSION}-${TARGET}"
echo "==> Wrote $OUT_DIR/$MAIN_ARCHIVE"

ARCHIVES=("$MAIN_ARCHIVE")

if [[ "$SKIP_SHIM" -eq 0 && "$TARGET" == *"-linux-"* ]]; then
  echo "==> Building containerd-shim-laravel-v1 for $TARGET (v$VERSION)"
  cargo build \
    --manifest-path "$ROOT/host/shim/Cargo.toml" \
    --release \
    --locked \
    --target "$TARGET" \
    --bin containerd-shim-laravel-v1

  SHIM_SRC="$ROOT/host/shim/target/$TARGET/release/containerd-shim-laravel-v1"
  if [[ ! -f "$SHIM_SRC" ]]; then
    echo "error: expected shim binary missing: $SHIM_SRC" >&2
    exit 1
  fi

  SHIM_STAGE="$WORK_DIR/containerd-shim-laravel-v1-v${VERSION}-${TARGET}"
  mkdir -p "$SHIM_STAGE"
  cp "$SHIM_SRC" "$SHIM_STAGE/containerd-shim-laravel-v1"
  if command -v strip >/dev/null 2>&1; then
    strip "$SHIM_STAGE/containerd-shim-laravel-v1" 2>/dev/null || true
  fi
  chmod 0755 "$SHIM_STAGE/containerd-shim-laravel-v1"
  cp "$ROOT/LICENSE.md" "$SHIM_STAGE/LICENSE.md"
  cp "$ROOT/CHANGELOG.md" "$SHIM_STAGE/CHANGELOG.md"

  SHIM_ARCHIVE="containerd-shim-laravel-v1-v${VERSION}-${TARGET}.tar.gz"
  tar -C "$WORK_DIR" -czf "$OUT_DIR/$SHIM_ARCHIVE" "containerd-shim-laravel-v1-v${VERSION}-${TARGET}"
  echo "==> Wrote $OUT_DIR/$SHIM_ARCHIVE"
  ARCHIVES+=("$SHIM_ARCHIVE")
fi

CHECKSUM_NAME="SHA256SUMS-${TARGET}.txt"
CHECKSUM_FILE="$OUT_DIR/$CHECKSUM_NAME"
(
  cd "$OUT_DIR"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "${ARCHIVES[@]}" > "$CHECKSUM_NAME"
  else
    shasum -a 256 "${ARCHIVES[@]}" > "$CHECKSUM_NAME"
  fi
)
echo "==> Wrote $CHECKSUM_FILE"
cat "$CHECKSUM_FILE"
