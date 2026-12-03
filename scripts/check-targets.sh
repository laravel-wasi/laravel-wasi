#!/usr/bin/env bash
# Checks every crate in ci/target-baseline.json on each target mode.
#
# An entry is "pass", or {"xfail": [..]} naming the crates that fail to compile. The run fails when
# a "pass" entry breaks, when an "xfail" entry starts passing, or when it fails on different crates.
# `--update` rewrites the baseline from what was observed instead of failing.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BASELINE="${ROOT_DIR}/ci/target-baseline.json"
MODE="all"
UPDATE="0"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --mode)
            MODE="$2"
            shift 2
            ;;
        --update)
            UPDATE="1"
            shift
            ;;
        *)
            echo "Unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"

python3 - "$ROOT_DIR" "$BASELINE" "$MODE" "$WASI_SDK_PATH" "$UPDATE" <<'EOF'
import json
import os
import re
import subprocess
import sys

root_dir, baseline_path, mode_arg, wasi_sdk, update = sys.argv[1:6]
update = update == "1"
framework = os.path.join(root_dir, "framework")

with open(baseline_path) as f:
    baseline = json.load(f)

modes_config = {
    "native": {"target": None, "feature": "runtime-native", "env": {}},
    "wasm32-wasip2": {
        "target": "wasm32-wasip2",
        "feature": "runtime-wasi",
        "env": {
            "CC_wasm32_wasip2": os.path.join(wasi_sdk, "bin", "clang"),
            "AR_wasm32_wasip2": os.path.join(wasi_sdk, "bin", "llvm-ar"),
            "RUSTFLAGS": "--cfg tokio_unstable",
        },
    },
    "wasm32-unknown-unknown": {
        "target": "wasm32-unknown-unknown",
        "feature": "runtime-workers",
        # `getrandom` 0.3 (through `ulid`) only reads from JavaScript when told to.
        "env": {"RUSTFLAGS": '--cfg getrandom_backend="wasm_js"'},
    },
}

selected_modes = list(modes_config) if mode_arg == "all" else [mode_arg]
for m in selected_modes:
    if m not in modes_config:
        sys.exit(f"Invalid mode: {m}")

if "wasm32-wasip2" in selected_modes and not os.path.exists(os.path.join(wasi_sdk, "bin", "clang")):
    sys.exit(f"wasi-sdk not found at {wasi_sdk}; run `just setup`")

metadata = json.loads(
    subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=framework,
        check=True,
        stdout=subprocess.PIPE,
        text=True,
    ).stdout
)
features_of = {p["name"]: set(p["features"]) for p in metadata["packages"]}

problems = []

for crate, expected_by_mode in baseline["crates"].items():
    for m in selected_modes:
        expected = expected_by_mode[m]
        cfg = modes_config[m]
        # --keep-going makes the set of failing crates independent of build order.
        cmd = ["cargo", "check", "-p", crate, "--lib", "--no-default-features", "--keep-going"]
        if cfg["target"]:
            cmd += ["--target", cfg["target"]]
        if cfg["feature"] in features_of[crate]:
            cmd += ["--features", cfg["feature"]]

        env = os.environ.copy()
        env.update(cfg["env"])
        proc = subprocess.run(
            cmd, cwd=framework, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
        )
        if proc.returncode == 0:
            actual = "pass"
        else:
            actual = {"xfail": sorted(set(re.findall(r"could not compile `([^`]+)`", proc.stdout)))}

        if actual == expected:
            status = "ok (pass)" if actual == "pass" else f"ok (xfail: {', '.join(actual['xfail'])})"
        elif update:
            status = "UPDATED"
            expected_by_mode[m] = actual
        elif expected == "pass":
            status = "REGRESSION"
            problems.append((crate, m, proc.stdout))
        elif actual == "pass":
            status = "FIXED"
            problems.append((crate, m, "now passes; run `scripts/check-targets.sh --update`"))
        else:
            status = "CHANGED"
            problems.append(
                (crate, m, f"expected to fail on {expected['xfail']}, failed on {actual['xfail']}\n{proc.stdout}")
            )

        print(f"{crate:28s} {m:24s} -> {status}", flush=True)

if update:
    with open(baseline_path, "w") as f:
        json.dump(baseline, f, indent=2)
        f.write("\n")

if problems:
    print("\nBASELINE MISMATCH:", file=sys.stderr)
    for crate, m, out in problems:
        print(f"\n=== {crate} [{m}] ===\n{out}", file=sys.stderr)
    sys.exit(1)
EOF
