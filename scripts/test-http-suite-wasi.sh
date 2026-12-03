#!/usr/bin/env bash
# The framework's HTTP suite (`tests/suite_http.rs`), built for `wasm32-wasip2` and run under
# Wasmtime. The tests in `ci/wasi-http-suite-skip.txt` are left out, and must still fail.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
SKIP_LIST="${ROOT_DIR}/ci/wasi-http-suite-skip.txt"
if [[ -x "${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}/wasmtime" ]]; then
    wasmtime="${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}/wasmtime"
else
    wasmtime="$(command -v wasmtime)" || { echo "wasmtime not found; run scripts/install-wasmtime.sh" >&2; exit 1; }
fi

cd "${ROOT_DIR}/framework"

export CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang"
export AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar"
export RUSTFLAGS="--cfg tokio_unstable"

suite="$(cargo test --locked -p laravel-rust --test http --target wasm32-wasip2 --no-run --message-format=json \
    | jq -r 'select(.reason == "compiler-artifact" and .target.name == "http" and .executable != null) | .executable')"
[[ -f "${suite}" ]] || { echo "the suite was not built" >&2; exit 1; }

# The guest sees the framework's directory, and a temporary directory of its own.
tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT
run=("${wasmtime}" run -Sinherit-network -Sallow-ip-name-lookup --dir . --dir "${tmp}" --env "TMPDIR=${tmp}" "${suite}")

mapfile -t skipped < <(grep -v -e '^#' -e '^$' "${SKIP_LIST}")
mapfile -t tests < <("${run[@]}" --list | sed -n 's/: test$//p')

declare -A known=()
for name in "${tests[@]}"; do
    known["${name}"]=1
done
for name in "${skipped[@]}"; do
    if [[ -z "${known[${name}]:-}" ]]; then
        echo "${SKIP_LIST} names \`${name}\`, which the suite does not have" >&2
        exit 1
    fi
done

skip=()
for name in "${skipped[@]}"; do
    skip+=(--skip "${name}")
done
"${run[@]}" --exact "${skip[@]}"

stale=0
for name in "${skipped[@]}"; do
    if "${run[@]}" --exact "${name}" >/dev/null 2>&1; then
        echo "\`${name}\` passes now; remove it from ${SKIP_LIST}" >&2
        stale=1
    fi
done
[[ "${stale}" == 0 ]]
echo "${#skipped[@]} skipped tests still fail, as ${SKIP_LIST} says"
