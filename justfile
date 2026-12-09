set shell := ["bash", "-euo", "pipefail", "-c"]

wasi_sdk_dir := env_var_or_default("WASI_SDK_PATH", justfile_directory() / ".wasi-sdk")

default:
    @just --list

# Install the portable Rust targets, WASI SDK, and starter frontend dependencies.
setup:
    rustup toolchain install --no-self-update
    rustup target add wasm32-wasip1 wasm32-wasip2 wasm32-unknown-unknown
    WASI_SDK_PATH="{{wasi_sdk_dir}}" ./scripts/install-wasi-sdk.sh
    cd starter && npm install

# Install the complete Linux x86-64 Devin toolchain, including Wasmtime, Spin, Workers tooling, and sqlite3.
setup-devin:
    ./scripts/setup-devin.sh

# Run native tests across the root workspace and framework/.
test-native:
    cargo test --workspace
    cd framework && cargo test --workspace --lib --bins
    cd framework && cargo test --features database-sqlite

# Run the contract tests: manifest, WIT world, laravel_rt and laravel_platform.
test-contracts:
    cargo test --workspace
    cd framework && cargo test -p laravel-wasi-rt

# Check all three target modes against ci/target-baseline.json.
check-targets:
    WASI_SDK_PATH="{{wasi_sdk_dir}}" ./scripts/check-targets.sh

# Check formatting across both workspaces.
fmt-check:
    cargo fmt --all -- --check
    cd framework && cargo fmt --all -- --check

# Run the laravel_rt suite on every target: native, Wasmtime and workerd.
test-rt:
    cd framework && cargo test -p laravel-wasi-rt
    ./scripts/install-wasmtime.sh
    ./scripts/test-rt-wasmtime.sh
    ./scripts/test-rt-workerd.sh

# Run laravel-rust-core's unit tests under Wasmtime and lint it on both wasm targets.
test-core-wasm:
    ./scripts/install-wasmtime.sh
    ./scripts/test-core-wasm.sh

# Run the runtime and discovery suites as a wasi:http component under `wasmtime serve` and Spin.
test-wasi-http:
    ./scripts/install-wasmtime.sh
    ./scripts/install-spin.sh
    ./scripts/test-wasi-http.sh

# Run the platform adapter contract suite under Spin, the laravel-wasi host, and in workerd (D1, KV, R2).
test-platform:
    ./scripts/install-spin.sh
    ./scripts/test-platform-spin.sh
    ./scripts/test-platform-host.sh
    ./scripts/test-rt-workerd.sh crates/platform/tests/workerd

# Run starter feature tests (native) and check WASI + Workers builds.
test-starter:
    cd starter && cargo test
    cd starter && CC_wasm32_wasip2="{{wasi_sdk_dir}}/bin/clang" AR_wasm32_wasip2="{{wasi_sdk_dir}}/bin/llvm-ar" RUSTFLAGS="--cfg tokio_unstable" cargo check --target wasm32-wasip2
    cd starter/workers && RUSTFLAGS='--cfg getrandom_backend="wasm_js"' cargo check --target wasm32-unknown-unknown

# Run the F1 cross-target conformance harness (native, host, spin, workerd).
test-conformance *ARGS:
    ./scripts/install-spin.sh
    WASI_SDK_PATH="{{wasi_sdk_dir}}" cargo run -p laravel-wasi-conformance -- {{ARGS}}
