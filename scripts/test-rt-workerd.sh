#!/usr/bin/env bash
# Runs a suite Worker inside workerd (wrangler's local runtime) and prints its report. The Worker is
# the directory given, or the laravel_rt one.
# Needs `worker-build` (cargo install worker-build) and either `npx` or `bun`.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WRANGLER_VERSION="4.170.0"
PORT="${PORT:-8791}"

cd "${ROOT_DIR}/${1:-framework/crates/rt/tests/workerd}"

if command -v npx >/dev/null; then
    runner=(npx --yes)
else
    runner=(bun x)
fi

log="$(mktemp)"
report="$(mktemp)"
"${runner[@]}" "wrangler@${WRANGLER_VERSION}" dev --local --port "${PORT}" >"${log}" 2>&1 &
wrangler=$!
trap 'kill "${wrangler}" 2>/dev/null || true; rm -f "${log}" "${report}"' EXIT

for _ in $(seq 1 300); do
    if ! kill -0 "${wrangler}" 2>/dev/null; then
        cat "${log}" >&2
        echo "wrangler exited before serving" >&2
        exit 1
    fi
    if status="$(curl -s -o "${report}" -w '%{http_code}' "http://127.0.0.1:${PORT}/")" \
        && [[ "${status}" != "000" ]]; then
        cat "${report}"
        if [[ "${status}" == "200" ]]; then
            exit 0
        fi
        cat "${log}" >&2
        echo "the suite failed in workerd (HTTP ${status})" >&2
        exit 1
    fi
    sleep 1
done

cat "${log}" >&2
echo "wrangler did not serve within 300 seconds" >&2
exit 1
