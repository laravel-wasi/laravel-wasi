#!/usr/bin/env bash
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"

# Pin build outputs to the repository target directory so bench.py, laravel.toml,
# and spin.toml always launch the freshly built artifacts.
export CARGO_TARGET_DIR="$ROOT/target"
WASI_SDK_PATH="${WASI_SDK_PATH:-$ROOT/.wasi-sdk}"

echo "==> Building unmodified upstream laravel-rust v0.2.0 native binary"
(cd "$HERE/upstream" && cargo build --release)

echo "==> Building laravel-wasi native release binary"
(cd "$HERE" && cargo build --release)

echo "==> Building wasm32-wasip2 release component"
(
  cd "$HERE"
  CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang" \
  AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar" \
  CFLAGS_wasm32_wasip2="--sysroot=${WASI_SDK_PATH}/share/wasi-sysroot" \
  RUSTFLAGS="--cfg tokio_unstable -C target-feature=+simd128" \
    cargo build --release --target wasm32-wasip2
)

echo "==> Building laravel-wasi-host release binary"
(cd "$ROOT" && cargo build --release -p laravel-wasi-host-core --bin laravel-wasi-host)

echo "==> Building Mailbox v2 guest module (wasm32-wasip2)"
(
  cd "$HERE/mailbox"
  # Mailbox v2 runs directly as a core Wasm module on laravel-wasi-ultra-host (which provides
  # the optional `laravel:crypto` native AES-NI/SHA-NI host imports), so skip component wrapping.
  CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang" \
  AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar" \
  CFLAGS_wasm32_wasip2="--sysroot=${WASI_SDK_PATH}/share/wasi-sysroot" \
  RUSTFLAGS="--cfg tokio_unstable -C target-feature=+simd128 -C link-arg=--skip-wit-component" \
    cargo build --release --target wasm32-wasip2
)

echo "==> Building laravel-wasi-ultra-host release binary"
(cd "$ROOT" && cargo build --release -p laravel-wasi-ultra-host --bin laravel-wasi-ultra-host)

echo "==> Building Spin WASIp3 component (wasm32-wasip2)"
(
  cd "$HERE/spin-p3"
  CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang" \
  AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar" \
  CFLAGS_wasm32_wasip2="--sysroot=${WASI_SDK_PATH}/share/wasi-sysroot" \
  RUSTFLAGS="--cfg tokio_unstable -C target-feature=+simd128" \
    cargo build --release --target wasm32-wasip2
)

if command -v worker-build >/dev/null 2>&1; then
  echo "==> Building Cloudflare Workers bundle"
  (cd "$HERE/workers" && worker-build --release)
else
  echo "==> Skipping Cloudflare Workers bundle (worker-build not in PATH)"
fi
