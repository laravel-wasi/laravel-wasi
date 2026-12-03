#!/usr/bin/env bash
# Runs the laravel_rt suite inside workerd (wrangler's local runtime) and prints its report.
# Needs `worker-build` (cargo install worker-build) and either `npx` or `bun`.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WRANGLER_VERSION="4.170.0"
PORT="${PORT:-8791}"

cd "${ROOT_DIR}/framework/crates/rt/tests/workerd"

if command -v npx >/dev/null; then
    runner=(npx --yes)
else
    runner=(bun x)
fi

log="$(mktemp)"
"${runner[@]}" "wrangler@${WRANGLER_VERSION}" dev --local --port "${PORT}" >"${log}" 2>&1 &
wrangler=$!
trap 'kill "${wrangler}" 2>/dev/null || true; rm -f "${log}"' EXIT

for _ in $(seq 1 300); do
    if ! kill -0 "${wrangler}" 2>/dev/null; then
        cat "${log}" >&2
        echo "wrangler exited before serving" >&2
        exit 1
    fi
    if status="$(curl -s -o /tmp/laravel-rt-workerd-report -w '%{http_code}' "http://127.0.0.1:${PORT}/")" \
        && [[ "${status}" != "000" ]]; then
        cat /tmp/laravel-rt-workerd-report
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
