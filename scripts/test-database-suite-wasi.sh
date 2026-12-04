#!/usr/bin/env bash
# The PostgreSQL tests of the framework's database suite (`tests/suite_database.rs`) and its tests of
# users kept in a model (`tests/model_users.rs`), built for `wasm32-wasip2` and run under Wasmtime
# against the server `LARAVEL_TEST_POSTGRES_URL` names, or one started in Docker. The guest opens the
# connection itself, over the sockets the host grants it.
#
# Each test runs in a process of its own: a panic aborts a WebAssembly guest, and would end the
# run. The tests in `ci/wasi-database-suite-skip.txt` are left out, and must still fail.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
SKIP_LIST="${ROOT_DIR}/ci/wasi-database-suite-skip.txt"
if [[ -x "${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}/wasmtime" ]]; then
    wasmtime="${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}/wasmtime"
else
    wasmtime="$(command -v wasmtime)" || { echo "wasmtime not found; run scripts/install-wasmtime.sh" >&2; exit 1; }
fi

# shellcheck source=scripts/lib/postgres.sh
source "${ROOT_DIR}/scripts/lib/postgres.sh"
start_postgres

cd "${ROOT_DIR}/framework"

export CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang"
export AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar"
# The suite's modules need the SQLite feature, and SQLx's SQLite driver names a function that SQLite
# leaves out on WASI. Nothing here calls it: the driver needs threads, so no SQLite test is run.
export RUSTFLAGS="--cfg tokio_unstable -C link-arg=--unresolved-symbols=ignore-all"

# The guest names the server by host name, which it resolves itself.
postgres_url="${LARAVEL_TEST_POSTGRES_URL/@127.0.0.1:/@localhost:}"

tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"; stop_postgres' EXIT
mapfile -t skipped < <(grep -v -e '^#' -e '^$' "${SKIP_LIST}")
declare -A skip=() known=()
for name in "${skipped[@]}"; do
    skip["${name}"]=1
done

passed=0
failed=()
stale=()

# `run_tests <test target> <libtest arguments that select its tests>...`
run_tests() {
    local target="$1" binary name output
    shift
    binary="$(cargo test --locked -p laravel-rust --test "${target}" --target wasm32-wasip2 \
        --features database-sqlite,database-postgres --no-run --message-format=json \
        | jq -r --arg target "${target}" \
            'select(.reason == "compiler-artifact" and .target.name == $target and .executable != null) | .executable')"
    [[ -f "${binary}" ]] || { echo "\`${target}\` was not built" >&2; exit 1; }

    local run=("${wasmtime}" run -Sinherit-network -Sallow-ip-name-lookup --dir . --dir "${tmp}" --env "TMPDIR=${tmp}"
        --env "LARAVEL_TEST_POSTGRES_URL=${postgres_url}" "${binary}")
    local tests
    mapfile -t tests < <("${run[@]}" --list "$@" | sed -n 's/: test$//p')
    (( ${#tests[@]} > 0 )) || { echo "\`${target}\` has no tests to run" >&2; exit 1; }

    for name in "${tests[@]}"; do
        known["${name}"]=1
        if output="$(timeout 120 "${run[@]}" --include-ignored --nocapture --exact "${name}" 2>&1)"; then
            if [[ -n "${skip[${name}]:-}" ]]; then
                stale+=("${name}")
            else
                passed=$((passed + 1))
            fi
        elif [[ -z "${skip[${name}]:-}" ]]; then
            failed+=("${name}")
            echo "FAILED ${name}"
            grep -v -e '^ *[0-9]*: 0x' -e "${postgres_url}" <<<"${output}" | tail -n 25
        fi
    done
}

run_tests database --ignored postgres
run_tests model_users

for name in "${skipped[@]}"; do
    [[ -n "${known[${name}]:-}" ]] || { echo "${SKIP_LIST} names \`${name}\`, which no suite has" >&2; exit 1; }
done
echo "${passed} passed; ${#failed[@]} failed; ${#skipped[@]} skipped"
for name in "${stale[@]}"; do
    echo "\`${name}\` passes now; remove it from ${SKIP_LIST}" >&2
done
[[ ${#failed[@]} == 0 && ${#stale[@]} == 0 ]]
