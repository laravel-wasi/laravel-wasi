#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BASELINE="${ROOT_DIR}/ci/target-baseline.json"
MODE="all"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --mode)
            MODE="$2"
            shift 2
            ;;
        *)
            echo "Unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"

python3 - "$ROOT_DIR" "$BASELINE" "$MODE" "$WASI_SDK_PATH" <<'EOF'
import json
import os
import subprocess
import sys

root_dir, baseline_path, mode_arg, wasi_sdk = sys.argv[1:5]

with open(baseline_path) as f:
    baseline = json.load(f)

modes_config = {
    "native": {
        "target": None,
        "extra_args": [],
        "env": {},
    },
    "wasm32-wasip2": {
        "target": "wasm32-wasip2",
        "extra_args": ["--no-default-features"],
        "env": {
            "CC_wasm32_wasip2": os.path.join(wasi_sdk, "bin", "clang"),
            "AR_wasm32_wasip2": os.path.join(wasi_sdk, "bin", "llvm-ar"),
            "RUSTFLAGS": "--cfg tokio_unstable",
        },
    },
    "wasm32-unknown-unknown": {
        "target": "wasm32-unknown-unknown",
        "extra_args": ["--no-default-features"],
        "env": {},
    },
}

selected_modes = list(modes_config.keys()) if mode_arg == "all" else [mode_arg]
for m in selected_modes:
    if m not in modes_config:
        sys.exit(f"Invalid mode: {m}")

regressions = []
improvements = []

for crate, expected_by_mode in baseline["crates"].items():
    for m in selected_modes:
        expected = expected_by_mode[m]
        cfg = modes_config[m]
        cmd = ["cargo", "check", "-p", crate, "--lib"]
        if cfg["target"]:
            cmd += ["--target", cfg["target"]]
        cmd += cfg["extra_args"]

        env = os.environ.copy()
        env.update(cfg["env"])

        proc = subprocess.run(
            cmd,
            cwd=os.path.join(root_dir, "framework"),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        actual = "pass" if proc.returncode == 0 else "xfail"

        if expected == "pass" and actual != "pass":
            status = "REGRESSION"
            regressions.append((crate, m, proc.stdout))
        elif expected == "xfail" and actual == "pass":
            status = "FIXED (update ci/target-baseline.json)"
            improvements.append((crate, m))
        else:
            status = f"ok ({actual})"

        print(f"{crate:28s} {m:24s} -> {status}", flush=True)

if improvements:
    print("\nNewly passing crates (flip to `pass` in ci/target-baseline.json):")
    for crate, m in improvements:
        print(f"  - {crate} [{m}]")

if regressions:
    print("\nREGRESSIONS DETECTED:", file=sys.stderr)
    for crate, m, out in regressions:
        print(f"\n=== {crate} [{m}] ===\n{out}", file=sys.stderr)
    sys.exit(1)
EOF
