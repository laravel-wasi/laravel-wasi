"""Same-run cross-runtime benchmark of the Laravel-WASI + Inertia compare app.

Mirrors leptos_wasi/benchmarks/compare/bench.py:
- Pins each server to --server-cpus (with TOKIO_WORKER_THREADS = CPU count)
- Pins oha to --client-cpus
- Checks every endpoint returns HTTP 200 + expected body before loading
- Runs --warmup seconds warmup and --duration seconds measurement per endpoint
  across --rounds rotated rounds; rejects any run with errors or non-200 status
- Writes server, round, endpoint, rps, p50_ms, p99_ms, peak_rss_kib to CSV

Usage:
    python3 bench.py --oha /tmp/oha --output results/4cpu
    python3 bench.py --oha /tmp/oha --server-cpus 0 --concurrency 16 --output results/1cpu
"""

import argparse
import csv
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import time
import urllib.request
from contextlib import contextmanager
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
FORM = "application/x-www-form-urlencoded"

COMMON_ENV = {
    "APP_NAME": "Welcome to Laravel X WASI!",
    "APP_ENV": "production",
    "APP_DEBUG": "false",
    "APP_URL": "http://127.0.0.1:18180",
    "APP_KEY": "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    "SESSION_DRIVER": "cookie",
}

# name: (method, path, body, headers, expected substring)
ENDPOINTS = {
    "counter page": ("GET", "/", None, {}, b'"component":"Counter"'),
    "about page": ("GET", "/about", None, {}, b'"component":"About"'),
    "inertia nav": (
        "GET",
        "/about",
        None,
        {"X-Inertia": "true", "X-Inertia-Version": "bench-v1"},
        b'"component":"About"',
    ),
    "get_count": ("POST", "/api/get_count", b"", {"Content-Type": FORM}, b"0"),
    "increment_count": (
        "POST",
        "/api/increment_count",
        b"current=41&operation_id=bench",
        {"Content-Type": FORM},
        b"42",
    ),
    "hello (GET json)": ("GET", "/api/hello", None, {}, b'{"message":"Hello, World!"}'),
    "static counter.js": ("GET", "/pkg/counter.js", None, {}, b"initCounter"),
}


def find_bin(preferred: str | None, fallback_path: Path, name: str) -> str:
    if preferred:
        if os.sep in preferred or (os.altsep and os.altsep in preferred):
            return preferred if os.path.isabs(preferred) else os.path.join(os.getcwd(), preferred)
        return preferred
    if fallback_path.is_file():
        return str(fallback_path)
    found = shutil.which(name)
    if found:
        return found
    return name


def servers(args):
    wasm = ROOT / "target/wasm32-wasip2/release/laravel-wasi-bench-compare.wasm"
    mailbox_wasm = ROOT / "target/wasm32-wasip2/release/laravel_wasi_bench_compare_mailbox.wasm"
    upstream_bin = ROOT / "target/release/laravel-rust-bench-upstream"
    host_bin = ROOT / "target/release/laravel-wasi-host"
    ultra_host_bin = ROOT / "target/release/laravel-wasi-ultra-host"
    wasmtime_bin = find_bin(args.wasmtime, ROOT / ".wasmtime/wasmtime", "wasmtime")
    spin_bin = find_bin(args.spin, ROOT / ".spin/spin", "spin")

    wasmtime_env_flags = []
    for k, v in COMMON_ENV.items():
        wasmtime_env_flags += ["--env", f"{k}={v}"]

    stacks = {
        "laravel-rust": [
            str(upstream_bin),
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "{port}",
        ],
        "laravel-wasi-ultra": [
            str(ultra_host_bin),
            "--listen",
            "{addr}",
            "--threads",
            str(cpu_count(args.server_cpus)),
            "--assets-dir",
            str(HERE / "public"),
            *wasmtime_env_flags,
            str(mailbox_wasm),
        ],
        "laravel-wasi": [
            str(host_bin),
            "--manifest",
            str(HERE / "laravel.toml"),
            "--requests-per-instance",
            "20000",
            "--concurrent-requests",
            str(max(args.concurrency, 64)),
            "--listen",
            "{addr}",
        ],
        "wasmtime": [
            wasmtime_bin,
            "serve",
            "-S",
            "cli=y",
            "-O",
            "opt-level=2",
            "--max-instance-reuse-count",
            "20000",
            *wasmtime_env_flags,
            "--addr",
            "{addr}",
            str(wasm),
        ],
        "spin-p3": [
            spin_bin,
            "up",
            "--from",
            str(HERE / "spin-p3/spin.toml"),
            "--listen",
            "{addr}",
            "--max-instance-reuse-count",
            "20000",
        ],
    }

    if args.server and "spin" in args.server:
        stacks["spin"] = [
            spin_bin,
            "up",
            "--from",
            str(HERE / "spin.toml"),
            "--listen",
            "{addr}",
        ]

    want_workerd = (
        ("workerd" in args.server) if args.server else args.include_workerd
    )
    if want_workerd:
        workerd_bin = shutil.which("workerd")
        if not workerd_bin:
            import glob
            candidates = sorted(
                glob.glob(
                    os.path.expanduser(
                        "~/.npm/_npx/*/node_modules/@cloudflare/workerd-*/bin/workerd"
                    )
                )
            )
            if candidates:
                workerd_bin = candidates[0]
        capnp = HERE / "workers/workerd.capnp"
        wasm_bundle = HERE / "workers/build/index_bg.wasm"
        if not (workerd_bin and capnp.is_file() and wasm_bundle.is_file()):
            raise RuntimeError(
                "direct workerd requires `workerd` in PATH (or cached @cloudflare/workerd), "
                f"{capnp}, and {wasm_bundle}; use --server wrangler for wrangler dev"
            )
        stacks["workerd"] = [
            workerd_bin,
            "serve",
            str(capnp),
            "--socket-addr",
            "http={addr}",
        ]

    if args.server and "wrangler" in args.server:
        wrangler = shutil.which("wrangler")
        cmd = [wrangler] if wrangler else ["npx", "--yes", "wrangler"]
        stacks["wrangler"] = [
            *cmd,
            "dev",
            "--config",
            str(HERE / "workers/wrangler.toml"),
            "--ip",
            "127.0.0.1",
            "--port",
            "{port}",
            "--no-live-reload",
        ]

    return stacks


def cpu_count(spec: str) -> int:
    count = 0
    for part in spec.split(","):
        lo, _, hi = part.partition("-")
        count += int(hi or lo) - int(lo) + 1
    return count


def request(base: str, endpoint: str):
    method, path, body, headers, _ = ENDPOINTS[endpoint]
    req = urllib.request.Request(base + path, data=body, method=method, headers=headers)
    with urllib.request.urlopen(req, timeout=10) as response:
        return response.status, response.read()


def check(base: str, endpoint: str):
    status, body = request(base, endpoint)
    expected = ENDPOINTS[endpoint][4]
    if status != 200 or expected not in body:
        raise RuntimeError(
            f"{endpoint}: status {status}, missing {expected!r} in {body[:200]!r}"
        )


def tree_rss_kib(root_pid: int) -> int:
    """Sum VmRSS across root_pid and its descendants (needed for spin/workerd)."""
    pids = [root_pid]
    total = 0
    seen = set()
    while pids:
        pid = pids.pop()
        if pid in seen:
            continue
        seen.add(pid)
        try:
            status = Path(f"/proc/{pid}/status").read_text()
            m = re.search(r"^VmRSS:\s+(\d+)", status, re.MULTILINE)
            if m:
                total += int(m[1])
            for task_dir in Path(f"/proc/{pid}/task").iterdir():
                children_file = task_dir / "children"
                if children_file.is_file():
                    for child in children_file.read_text().split():
                        pids.append(int(child))
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
    return total


def run_oha(args, base: str, endpoint: str, seconds: int, log: Path, pid: int):
    method, path, body, headers, _ = ENDPOINTS[endpoint]
    command = [
        "taskset",
        "-c",
        args.client_cpus,
        args.oha,
        "--no-tui",
        "--output-format",
        "json",
        "--http-version",
        "1.1",
        "-w",
        "-z",
        f"{seconds}s",
        "-c",
        str(args.concurrency),
        "-m",
        method,
    ]
    for name, value in headers.items():
        command += ["-H", f"{name}: {value}"]
    if body is not None:
        command += ["-d", body.decode()]
    command.append(base + path)
    peak = 0
    with log.open("w") as out, subprocess.Popen(
        command, stdout=out, stderr=subprocess.STDOUT
    ) as client:
        while client.poll() is None:
            peak = max(peak, tree_rss_kib(pid))
            time.sleep(0.25)
    result = json.loads(log.read_text())
    codes = result["statusCodeDistribution"]
    if (
        client.returncode
        or result["errorDistribution"]
        or any(int(code) != 200 for code in codes)
    ):
        raise RuntimeError(f"invalid load run for {endpoint}; see {log}")
    latency = result["latencyPercentiles"]
    return (
        result["summary"]["requestsPerSec"],
        latency["p50"] * 1000,
        latency["p99"] * 1000,
        peak,
    )


@contextmanager
def running(args, command, log: Path, addr: str, port: int):
    host, _ = addr.rsplit(":", 1)
    with socket.socket() as probe:
        if probe.connect_ex((host, port)) == 0:
            raise RuntimeError(f"{addr} already in use")
    workers = str(cpu_count(args.server_cpus))
    env = dict(os.environ, **COMMON_ENV, WORKERS=workers, TOKIO_WORKER_THREADS=workers)
    expanded = [
        part.replace("{addr}", addr).replace("{port}", str(port)) for part in command
    ]
    with log.open("w") as out:
        server = subprocess.Popen(
            ["taskset", "-c", args.server_cpus, *expanded],
            stdout=out,
            stderr=subprocess.STDOUT,
            env=env,
            cwd=HERE,
            start_new_session=True,
        )
    try:
        for _ in range(900):
            try:
                check(f"http://{addr}", "counter page")
                break
            except Exception:
                if server.poll() is not None:
                    raise RuntimeError(f"server exited; see {log}")
                time.sleep(0.1)
        else:
            raise RuntimeError(f"server not ready; see {log}")
        yield server.pid
    finally:
        try:
            os.killpg(server.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            server.wait(timeout=5)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(server.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            server.wait()
        for _ in range(50):
            with socket.socket() as probe:
                if probe.connect_ex((host, port)) != 0:
                    break
            time.sleep(0.1)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--oha", default=shutil.which("oha") or "/tmp/oha")
    parser.add_argument("--wasmtime", default=None)
    parser.add_argument("--spin", default=None)
    parser.add_argument("--output", type=Path, default=HERE / "results/latest")
    parser.add_argument("--server-cpus", default="0-3")
    parser.add_argument("--client-cpus", default="4-7")
    parser.add_argument("--concurrency", type=int, default=64)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--warmup", type=int, default=2)
    parser.add_argument("--duration", type=int, default=8)
    parser.add_argument("--port", type=int, default=18180)
    parser.add_argument("--include-workerd", action="store_true")
    parser.add_argument("--server", action="append", help="only these servers")
    parser.add_argument("--endpoint", action="append", help="only these endpoints")
    args = parser.parse_args()

    stacks = servers(args)
    names = args.server or list(stacks)
    endpoints = args.endpoint or list(ENDPOINTS)
    args.output.mkdir(parents=True, exist_ok=True)
    addr = f"127.0.0.1:{args.port}"
    base = f"http://{addr}"

    final_csv = args.output / "measurements.csv"
    tmp_csv = args.output / "measurements.csv.tmp"
    with tmp_csv.open("w", newline="") as data:
        writer = csv.writer(data, lineterminator="\n")
        writer.writerow(
            ("server", "round", "endpoint", "rps", "p50_ms", "p99_ms", "peak_rss_kib")
        )
        for round_index in range(args.rounds):
            shift = round_index % len(names)
            for name in names[shift:] + names[:shift]:
                tag = f"{round_index + 1}-{re.sub(r'[^a-z0-9]+', '_', name)}"
                with running(
                    args, stacks[name], args.output / f"{tag}.server.log", addr, args.port
                ) as pid:
                    for index, endpoint in enumerate(endpoints):
                        check(base, endpoint)
                        log = args.output / f"{tag}-{index}"
                        if args.warmup:
                            run_oha(
                                args,
                                base,
                                endpoint,
                                args.warmup,
                                log.with_suffix(".warmup.json"),
                                pid,
                            )
                        row = (
                            name,
                            round_index + 1,
                            endpoint,
                            *run_oha(
                                args,
                                base,
                                endpoint,
                                args.duration,
                                log.with_suffix(".json"),
                                pid,
                            ),
                        )
                        writer.writerow(row)
                        data.flush()
                        print(*row, sep="\t", flush=True)
    os.replace(tmp_csv, final_csv)


if __name__ == "__main__":
    main()
