#!/usr/bin/env bash
# Rotated A/B throughput benchmark comparing two laravel-wasi-ultra-host binaries on identical CPUs.
# Usage:
#   ./benchmarks/compare/ab-custom-host.sh <base_bin> <cand_bin> [cpus=1|4] [rounds=3] [extra_cand_args...]
set -euo pipefail

BASE_BIN="${1:?usage: $0 <base_bin> <cand_bin> [cpus=1|4] [rounds=3] [extra_cand_args...]}"
CAND_BIN="${2:?usage: $0 <base_bin> <cand_bin> [cpus=1|4] [rounds=3] [extra_cand_args...]}"
CPUS="${3:-4}"
ROUNDS="${4:-3}"
shift 4 || true
EXTRA_CAND_ARGS=("$@")

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
OHA="${OHA:-$(command -v oha || echo "$HOME/.local/bin/oha")}"
WASM="${WASM:-$HERE/mailbox/target/wasm32-wasip2/release/laravel_wasi_bench_compare_mailbox.wasm}"
[[ -f "$WASM" ]] || WASM="$ROOT/target/wasm32-wasip2/release/laravel_wasi_bench_compare_mailbox.wasm"
ASSETS="$HERE/public"
PORT=18281

if [[ "$CPUS" == "1" ]]; then
    SRV_CPUS="0"
    CLI_CPUS="1-3"
    CONNS=16
else
    SRV_CPUS="0-3"
    CLI_CPUS="4-7"
    CONNS=64
fi

ENDPOINTS=(
    "counter|GET|/||"
    "about|GET|/about||"
    "inertia_nav|GET|/about|X-Inertia: true;X-Inertia-Version: bench-v1|"
    "get_count|POST|/api/get_count||"
    "increment_count|POST|/api/increment_count|Content-Type: application/x-www-form-urlencoded|current=41&operation_id=bench"
    "hello|GET|/api/hello||"
    "static_js|GET|/pkg/counter.js||"
)

TMPCSV="$(mktemp)"
ACTIVE_PID=""
ACTIVE_LOG=""
cleanup() {
    if [[ -n "$ACTIVE_PID" ]]; then
        kill "$ACTIVE_PID" 2>/dev/null || true
        wait "$ACTIVE_PID" 2>/dev/null || true
        ACTIVE_PID=""
    fi
    if [[ -n "$ACTIVE_LOG" ]]; then
        rm -f "$ACTIVE_LOG"
        ACTIVE_LOG=""
    fi
    rm -f "$TMPCSV"
}
trap cleanup EXIT INT TERM
echo "round,variant,endpoint,rps,p99_ms" > "$TMPCSV"

run_one() {
    local round="$1" variant="$2" bin="$3"
    shift 3
    local extra=("$@")
    if python3 -c "import socket, sys; s = socket.socket(); res = s.connect_ex(('127.0.0.1', $PORT)); s.close(); sys.exit(0 if res != 0 else 1)"; then
        :
    else
        echo "Port $PORT is already occupied before launching $variant" >&2
        exit 1
    fi
    local log
    log="$(mktemp)"
    ACTIVE_LOG="$log"
    taskset -c "$SRV_CPUS" "$bin" \
        --listen "127.0.0.1:${PORT}" \
        --threads "$CPUS" \
        --assets-dir "$ASSETS" \
        --env APP_ENV=local \
        --env APP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA= \
        "${extra[@]}" \
        "$WASM" >"$log" 2>&1 &
    local pid=$!
    ACTIVE_PID="$pid"

    local ready=0
    for _ in $(seq 1 240); do
        if ! kill -0 "$pid" 2>/dev/null; then
            echo "Server exited prematurely ($variant):" >&2
            cat "$log" >&2
            exit 1
        fi
        if curl -sf "http://127.0.0.1:${PORT}/api/hello" >/dev/null 2>&1; then
            ready=1
            break
        fi
        sleep 0.25
    done
    if [[ "$ready" -ne 1 ]]; then
        echo "Server failed to start ($variant):" >&2
        cat "$log" >&2
        exit 1
    fi

    for spec in "${ENDPOINTS[@]}"; do
        IFS='|' read -r name method path hdrs body <<< "$spec"
        local oha_args=(-c "$CONNS" -z 4s -w --no-tui --output-format json -m "$method")
        local warm_args=(-c "$CONNS" -z 1s -w --no-tui -m "$method")
        if [[ -n "$hdrs" ]]; then
            IFS=';' read -ra hlist <<< "$hdrs"
            for h in "${hlist[@]}"; do
                oha_args+=(-H "$h")
                warm_args+=(-H "$h")
            done
        fi
        if [[ -n "$body" ]]; then
            oha_args+=(-d "$body")
            warm_args+=(-d "$body")
        fi
        # 1s warmup
        taskset -c "$CLI_CPUS" "$OHA" "${warm_args[@]}" "http://127.0.0.1:${PORT}${path}" >/dev/null 2>&1
        local json
        json="$(taskset -c "$CLI_CPUS" "$OHA" "${oha_args[@]}" "http://127.0.0.1:${PORT}${path}")"
        local parsed
        parsed="$(python3 -c '
import json, sys
d = json.loads(sys.stdin.read())
errors = d.get("errorDistribution", {})
if errors:
    raise SystemExit(f"transport errors: {errors}")
status = d.get("statusCodeDistribution", {})
non200 = sum(v for k, v in status.items() if k != "200")
if non200 > 0 or int(status.get("200", 0)) == 0:
    raise SystemExit(f"non-200 responses: {status}")
rps = d["summary"]["requestsPerSec"]
p99 = d["latencyPercentiles"]["p99"] * 1000.0
print(f"{rps:.1f},{p99:.2f}")
' <<< "$json")"
        echo "${round},${variant},${name},${parsed}" >> "$TMPCSV"
    done

    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    ACTIVE_PID=""
    rm -f "$log"
    ACTIVE_LOG=""
}

if ! [[ "$ROUNDS" =~ ^[1-9][0-9]*$ ]]; then
    echo "ROUNDS must be a positive integer (got: '$ROUNDS')" >&2
    exit 1
fi

for r in $(seq 1 "$ROUNDS"); do
    if (( r % 2 == 1 )); then
        run_one "$r" base "$BASE_BIN"
        run_one "$r" cand "$CAND_BIN" "${EXTRA_CAND_ARGS[@]}"
    else
        run_one "$r" cand "$CAND_BIN" "${EXTRA_CAND_ARGS[@]}"
        run_one "$r" base "$BASE_BIN"
    fi
done

python3 - "$TMPCSV" "$CPUS" "$ROUNDS" <<'PY'
import csv, statistics, sys
from collections import defaultdict

rows = list(csv.DictReader(open(sys.argv[1])))
if not rows:
    raise SystemExit("FAIL: no benchmark measurements recorded")
cpus, rounds = sys.argv[2], sys.argv[3]
by_ep = defaultdict(lambda: {"base": [], "cand": [], "base_p99": [], "cand_p99": []})
order = []
for r in rows:
    ep = r["endpoint"]
    if ep not in order:
        order.append(ep)
    v = r["variant"]
    by_ep[ep][v].append(float(r["rps"]))
    by_ep[ep][f"{v}_p99"].append(float(r["p99_ms"]))

print(f"\n=== A/B Summary ({cpus} CPU, {rounds} rotated rounds, median req/s) ===")
print(f"{'Endpoint':<18} {'Base req/s':>12} {'Cand req/s':>12} {'Delta':>9} {'Base p99':>10} {'Cand p99':>10}")
regressions = 0
for ep in order:
    b = statistics.median(by_ep[ep]["base"])
    c = statistics.median(by_ep[ep]["cand"])
    bp = statistics.median(by_ep[ep]["base_p99"])
    cp = statistics.median(by_ep[ep]["cand_p99"])
    pct = (c - b) / b * 100.0
    flag = " <-- REGRESSION" if pct < -3.0 else ""
    if pct < -3.0:
        regressions += 1
    print(f"{ep:<18} {b:>12,.0f} {c:>12,.0f} {pct:>+8.1f}% {bp:>9.2f}ms {cp:>9.2f}ms{flag}")
if regressions:
    print(f"\nFAIL: {regressions} endpoint(s) regressed > 3%")
    sys.exit(2)
print("\nPASS: zero regressions (> -3%)")
PY
