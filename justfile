set shell := ["bash", "-euo", "pipefail", "-c"]

wasi_sdk_version := "25"
wasi_sdk_dir := env_var_or_default("WASI_SDK_PATH", justfile_directory() / ".wasi-sdk")

default:
    @just --list

# Install pinned Rust targets and wasi-sdk 25 (for ring/C deps on wasm32-wasip2).
setup:
    rustup target add wasm32-wasip2 wasm32-unknown-unknown
    @if [ ! -x "{{wasi_sdk_dir}}/bin/clang" ]; then \
        echo "Installing wasi-sdk {{wasi_sdk_version}} into {{wasi_sdk_dir}}..."; \
        mkdir -p "{{wasi_sdk_dir}}"; \
        os="$(uname -s | tr '[:upper:]' '[:lower:]')"; \
        arch="$(uname -m)"; \
        case "${os}-${arch}" in \
            linux-x86_64) triple="x86_64-linux" ;; \
            linux-aarch64) triple="arm64-linux" ;; \
            darwin-arm64) triple="arm64-macos" ;; \
            darwin-x86_64) triple="x86_64-macos" ;; \
            *) echo "Unsupported platform: ${os}-${arch}" >&2; exit 1 ;; \
        esac; \
        url="https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-{{wasi_sdk_version}}/wasi-sdk-{{wasi_sdk_version}}.0-${triple}.tar.gz"; \
        curl -fsSL "$url" | tar -xz --strip-components=1 -C "{{wasi_sdk_dir}}"; \
    else \
        echo "wasi-sdk already present at {{wasi_sdk_dir}}"; \
    fi
    @echo "Setup complete."
    @echo "  rustc:    $(rustc --version)"
    @echo "  wasi-sdk: {{wasi_sdk_dir}}/bin/clang"

# Run native tests across the root workspace and framework/.
test-native:
    cargo test --workspace
    cd framework && cargo test --workspace --lib --bins

# Run contract doc-tests for laravel_rt and laravel_platform.
test-contracts:
    cargo test --workspace
    cd framework && cargo test -p laravel-wasi-rt -p laravel-wasi-platform

# Check all three target modes against ci/target-baseline.json.
check-targets:
    WASI_SDK_PATH="{{wasi_sdk_dir}}" ./scripts/check-targets.sh

# Check formatting across both workspaces.
fmt-check:
    cargo fmt --all -- --check
    cd framework && cargo fmt --all -- --check
