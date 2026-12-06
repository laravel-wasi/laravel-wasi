#!/usr/bin/env python3
"""G1 benchmark & budget gate for Laravel-WASI.

Measures:
  1. Wasm binary sizes (raw + gzipped bytes) for conformance/starter WASI & Workers artifacts.
  2. Cold-start latency (spawn -> first HTTP 200 on /up) p50/p95 in ms.
  3. Warm request latency (N sequential GET /json requests) p50/p95 in ms.

When `--enforce` is passed, checks measured values against `ci/budgets.json`
and exits non-zero if any budget is exceeded.
"""

from __future__ import annotations

import argparse
import gzip
import json
import math
import os
import signal
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

ARTIFACTS = {
    "conformance_wasi": ROOT
    / "conformance/app/target/wasm32-wasip2/release/laravel-wasi-conformance-app.wasm",
    "conformance_workers": ROOT / "conformance/workers/build/index_bg.wasm",
    "starter_wasi": ROOT
    / "starter/target/wasm32-wasip2/release/laravel-wasi-starter.wasm",
    "starter_workers": ROOT / "starter/workers/build/index_bg.wasm",
}


def percentile(samples: list[float], pct: float) -> float:
    if not samples:
        return 0.0
    ordered = sorted(samples)
    idx = max(0, min(len(ordered) - 1, math.ceil((pct / 100.0) * len(ordered)) - 1))
    return round(ordered[idx], 2)


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def http_get_ok(url: str, timeout: float = 2.0) -> bool:
    try:
        with urllib.request.urlopen(url, timeout=timeout) as resp:
            resp.read()
            return resp.status == 200
    except Exception:
        return False


def stop_proc(proc: subprocess.Popen[bytes]) -> None:
    if proc.poll() is not None:
        return
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        proc.wait(timeout=5)


def measure_sizes(selected: list[str] | None) -> dict[str, dict[str, int]]:
    results: dict[str, dict[str, int]] = {}
    if selected:
        unknown = [name for name in selected if name not in ARTIFACTS]
        if unknown:
            raise ValueError(f"unknown artifact(s): {', '.join(unknown)}")
    for name, path in ARTIFACTS.items():
        if selected and name not in selected:
            continue
        if not path.is_file():
            if selected:
                raise FileNotFoundError(f"missing requested artifact `{name}`: {path}")
            continue
        data = path.read_bytes()
        gz = gzip.compress(data, compresslevel=6)
        results[name] = {
            "raw_bytes": len(data),
            "gzip_bytes": len(gz),
        }
    return results


def spawn_target(target: str, port: int) -> subprocess.Popen[bytes]:
    env = os.environ.copy()
    if target == "native":
        bin_path = ROOT / "conformance/app/target/release/laravel-wasi-conformance-app"
        if not bin_path.is_file():
            raise FileNotFoundError(f"missing native binary: {bin_path}")
        env["APP_ENV"] = "testing"
        env["APP_DEBUG"] = "false"
        env["APP_KEY"] = "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
        env["APP_NAME"] = "Laravel WASI Conformance"
        env["CACHE_STORE"] = "memory"
        env["SESSION_DRIVER"] = "cookie"
        env["APP_PORT"] = str(port)
        env["PORT"] = str(port)
        cmd = [str(bin_path), "serve", "--host", "127.0.0.1", "--port", str(port)]
        cwd = ROOT / "conformance/app"
    elif target == "host":
        host_bin = ROOT / "target/release/laravel-wasi-host"
        if not host_bin.is_file():
            host_bin = ROOT / "target/debug/laravel-wasi-host"
        if not host_bin.is_file():
            raise FileNotFoundError(f"missing host binary: {host_bin}")
        cmd = [
            str(host_bin),
            "--manifest",
            str(ROOT / "conformance/app/laravel.toml"),
            "--listen",
            f"127.0.0.1:{port}",
            str(ARTIFACTS["conformance_wasi"]),
        ]
        cwd = ROOT
    elif target == "spin":
        spin_bin = ROOT / ".spin/spin"
        if not spin_bin.is_file():
            spin_bin = Path("spin")
        cmd = [
            str(spin_bin),
            "up",
            "-f",
            str(ROOT / "conformance/app/spin.toml"),
            "--listen",
            f"127.0.0.1:{port}",
        ]
        cwd = ROOT / "conformance/app"
    elif target == "workerd":
        env["WRANGLER_SEND_METRICS"] = "false"
        cmd = [
            "npx",
            "--no-install",
            "wrangler",
            "dev",
            "--local",
            "--ip",
            "127.0.0.1",
            "--port",
            str(port),
            "--no-live-reload",
        ]
        cwd = ROOT / "conformance/workers"
    else:
        raise ValueError(f"unknown target: {target}")

    return subprocess.Popen(
        cmd,
        cwd=str(cwd),
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )


def bench_target(
    target: str, cold_runs: int, warm_requests: int
) -> dict[str, float | int]:
    cold_ms: list[float] = []
    warm_ms: list[float] = []

    for run_idx in range(cold_runs):
        port = free_port()
        url_up = f"http://127.0.0.1:{port}/up"
        url_json = f"http://127.0.0.1:{port}/json"
        t0 = time.perf_counter()
        proc = spawn_target(target, port)
        try:
            deadline = t0 + 30.0
            ready = False
            while time.perf_counter() < deadline:
                if proc.poll() is not None:
                    raise RuntimeError(
                        f"target `{target}` exited early with code {proc.returncode}"
                    )
                if http_get_ok(url_up, timeout=0.5):
                    cold_ms.append((time.perf_counter() - t0) * 1000.0)
                    ready = True
                    break
                time.sleep(0.01)
            if not ready:
                raise TimeoutError(f"target `{target}` did not respond on /up in 30s")

            # On the final run, measure warm request latency.
            if run_idx == cold_runs - 1:
                # 5 warmup requests
                for _ in range(5):
                    http_get_ok(url_json, timeout=2.0)
                for _ in range(warm_requests):
                    rt0 = time.perf_counter()
                    if not http_get_ok(url_json, timeout=5.0):
                        raise RuntimeError(f"target `{target}` failed GET /json")
                    warm_ms.append((time.perf_counter() - rt0) * 1000.0)
        finally:
            stop_proc(proc)

    return {
        "cold_runs": len(cold_ms),
        "cold_p50_ms": percentile(cold_ms, 50),
        "cold_p95_ms": percentile(cold_ms, 95),
        "warm_requests": len(warm_ms),
        "warm_p50_ms": percentile(warm_ms, 50),
        "warm_p95_ms": percentile(warm_ms, 95),
    }


def check_budgets(report: dict, budgets_path: Path) -> list[str]:
    budgets = json.loads(budgets_path.read_text())
    violations: list[str] = []

    for name, metrics in report.get("sizes", {}).items():
        limit = budgets.get("sizes", {}).get(name)
        if not limit:
            continue
        if "max_raw_bytes" in limit and metrics["raw_bytes"] > limit["max_raw_bytes"]:
            violations.append(
                f"size `{name}` raw_bytes={metrics['raw_bytes']} > budget {limit['max_raw_bytes']}"
            )
        if (
            "max_gzip_bytes" in limit
            and metrics["gzip_bytes"] > limit["max_gzip_bytes"]
        ):
            violations.append(
                f"size `{name}` gzip_bytes={metrics['gzip_bytes']} > budget {limit['max_gzip_bytes']}"
            )

    for target, metrics in report.get("latency", {}).items():
        limit = budgets.get("latency", {}).get(target)
        if not limit:
            continue
        for key in ("cold_p50_ms", "cold_p95_ms", "warm_p50_ms", "warm_p95_ms"):
            budget_key = f"max_{key}"
            if budget_key in limit and metrics[key] > limit[budget_key]:
                violations.append(
                    f"latency `{target}` {key}={metrics[key]}ms > budget {limit[budget_key]}ms"
                )

    return violations


def main() -> int:
    parser = argparse.ArgumentParser(description="G1 benchmark & budget gate")
    parser.add_argument(
        "--sizes-only", action="store_true", help="Only measure Wasm binary sizes"
    )
    parser.add_argument(
        "--artifacts",
        default="",
        help="Comma-separated artifact names to measure (default: all present)",
    )
    parser.add_argument(
        "--targets",
        default="native,host,spin",
        help="Comma-separated latency targets (native,host,spin,workerd)",
    )
    parser.add_argument("--cold-runs", type=int, default=5)
    parser.add_argument("--warm-requests", type=int, default=50)
    parser.add_argument("--budgets", default=str(ROOT / "ci/budgets.json"))
    parser.add_argument("--enforce", action="store_true")
    parser.add_argument("--json", dest="json_out", default="")
    args = parser.parse_args()

    if not args.sizes_only:
        if args.cold_runs < 1:
            print("error: --cold-runs must be >= 1", file=sys.stderr)
            return 2
        if args.warm_requests < 1:
            print("error: --warm-requests must be >= 1", file=sys.stderr)
            return 2

    selected_artifacts = [a.strip() for a in args.artifacts.split(",") if a.strip()]
    report: dict = {"sizes": measure_sizes(selected_artifacts or None), "latency": {}}

    if not args.sizes_only:
        targets = [t.strip() for t in args.targets.split(",") if t.strip()]
        for target in targets:
            report["latency"][target] = bench_target(
                target, args.cold_runs, args.warm_requests
            )

    print(json.dumps(report, indent=2))
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(report, indent=2) + "\n")

    if args.enforce:
        if not report["sizes"]:
            print(
                "\nG1 budget error: no Wasm artifacts found to measure (build release artifacts first).",
                file=sys.stderr,
            )
            return 1
        violations = check_budgets(report, Path(args.budgets))
        if violations:
            print("\nG1 budget violations:", file=sys.stderr)
            for v in violations:
                print(f"  - {v}", file=sys.stderr)
            return 1
        print("\nG1 budgets: PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
