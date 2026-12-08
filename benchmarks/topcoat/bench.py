#!/usr/bin/env python3
"""Same-run apples-to-apples benchmark: Laravel-WASI + Inertia vs Topcoat (Native & WASI).

Measures all four servers on the same machine, same CPU pinning, same concurrency,
and same warmup/duration across rotated rounds:
  1. native-inertia   (laravel-rust native + Inertia)
  2. wasi-inertia     (laravel-wasi-server + Inertia wasm32-wasip2)
  3. native-topcoat   (laravel-rust native + Topcoat SSR)
  4. wasi-topcoat     (laravel-wasi-server + Topcoat SSR wasm32-wasip2)

Records req/s, p50_ms, p99_ms, peak_rss_kib, and binary/wasm sizes.
"""

import argparse
import csv
import json
import os
import re
import signal
import socket
import statistics
import subprocess
import time
import urllib.request
from contextlib import contextmanager
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
COMPARE = ROOT / "benchmarks" / "compare"

COMMON_ENV = {
    "APP_NAME": "Welcome to Laravel X WASI!",
    "APP_ENV": "production",
    "APP_DEBUG": "false",
    "APP_KEY": "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    "SESSION_DRIVER": "cookie",
}


def find_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def wait_ready(port: int, timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout
    url = f"http://127.0.0.1:{port}/up"
    while time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=1.0) as resp:
                if resp.status == 200:
                    return
        except Exception:
            time.sleep(0.05)
    raise RuntimeError(f"server on port {port} did not become ready within {timeout}s")


def read_peak_rss_kib(pid: int) -> int:
    try:
        status = Path(f"/proc/{pid}/status").read_text()
    except OSError:
        return 0
    for line in status.splitlines():
        if line.startswith("VmHWM:") or line.startswith("VmRSS:"):
            m = re.search(r"(\d+)", line)
            if m and line.startswith("VmHWM:"):
                return int(m.group(1))
    return 0


def parse_cpu_count(spec: str) -> int:
    count = 0
    for part in spec.split(","):
        if "-" in part:
            lo, hi = part.split("-", 1)
            count += int(hi) - int(lo) + 1
        elif part.strip():
            count += 1
    return max(count, 1)


def discover_topcoat_procedure_path(port: int) -> str:
    """Fetch / and extract the emitted Topcoat procedure endpoint from the rendered HTML."""
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=5.0) as resp:
        html = resp.read().decode("utf-8", errors="replace")
    m = re.search(r"/_topcoat/runtime/procedures/[0-9a-f]+", html)
    if not m:
        raise RuntimeError(f"could not find Topcoat procedure path in GET /: {html[:300]!r}")
    return m.group(0)


@contextmanager
def start_server(name: str, cmd: list[str], port: int, server_cpus: str, cwd: Path):
    env = os.environ.copy()
    env.update(COMMON_ENV)
    env["APP_URL"] = f"http://127.0.0.1:{port}"
    env["SERVER_HOST"] = "127.0.0.1"
    env["SERVER_PORT"] = str(port)
    env["PORT"] = str(port)
    env["TOKIO_WORKER_THREADS"] = str(parse_cpu_count(server_cpus))

    full_cmd = ["taskset", "-c", server_cpus, *cmd]
    proc = subprocess.Popen(
        full_cmd,
        cwd=str(cwd),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    try:
        wait_ready(port)
        yield proc
    finally:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)


def run_oha(
    oha: str,
    client_cpus: str,
    url: str,
    method: str,
    body: bytes | None,
    headers: dict[str, str],
    concurrency: int,
    duration: int,
) -> dict:
    cmd = [
        "taskset",
        "-c",
        client_cpus,
        oha,
        "-z",
        f"{duration}s",
        "-w",
        "-c",
        str(concurrency),
        "--no-tui",
        "--output-format",
        "json",
        "-m",
        method,
    ]
    for k, v in headers.items():
        cmd.extend(["-H", f"{k}: {v}"])
    if body is not None:
        cmd.extend(["-d", body.decode("utf-8")])
    cmd.append(url)
    out = subprocess.check_output(cmd, text=True)
    return json.loads(out)


def verify_endpoint(port: int, method: str, path: str, body: bytes | None, headers: dict[str, str], expect: bytes):
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}{path}",
        data=body,
        method=method,
        headers=headers,
    )
    with urllib.request.urlopen(req, timeout=5.0) as resp:
        raw = resp.read()
        if resp.status != 200 or expect not in raw:
            raise RuntimeError(
                f"{method} {path} verification failed: status={resp.status}, expected {expect!r} in {raw[:200]!r}"
            )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--oha", default="/tmp/oha")
    parser.add_argument("--server-cpus", default="0-3")
    parser.add_argument("--client-cpus", default="4-7")
    parser.add_argument("--concurrency", type=int, default=64)
    parser.add_argument("--warmup", type=int, default=2)
    parser.add_argument("--duration", type=int, default=5)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--output", default=str(HERE / "results"))
    args = parser.parse_args()

    out_dir = Path(args.output)
    out_dir.mkdir(parents=True, exist_ok=True)

    server_bin = ROOT / "target" / "release" / "laravel-wasi-server"
    native_inertia_bin = COMPARE / "target" / "release" / "laravel-wasi-bench-compare"
    server_inertia_wasm = (
        COMPARE / "mailbox" / "target" / "wasm32-wasip2" / "release" / "laravel_wasi_bench_compare_mailbox.wasm"
    )
    native_topcoat_bin = HERE / "target" / "release" / "laravel-wasi-bench-topcoat"
    server_topcoat_wasm = (
        HERE / "mailbox" / "target" / "wasm32-wasip2" / "release" / "laravel_wasi_bench_topcoat_mailbox.wasm"
    )

    for p in [server_bin, native_inertia_bin, server_inertia_wasm, native_topcoat_bin, server_topcoat_wasm]:
        if not p.is_file():
            raise FileNotFoundError(f"missing built artifact: {p}")

    threads = str(parse_cpu_count(args.server_cpus))
    server_specs = [
        ("native-inertia", "inertia", [str(native_inertia_bin), "serve", "--host", "127.0.0.1", "--port", "{PORT}"], COMPARE),
        (
            "server-inertia",
            "inertia",
            [
                str(server_bin),
                "--listen",
                "127.0.0.1:{PORT}",
                "--threads",
                threads,
                "--no-epoch",
                "--max-instance-reuse-count",
                "0",
                "--env",
                "APP_NAME=Welcome to Laravel X WASI!",
                "--env",
                "APP_URL=http://127.0.0.1:{PORT}",
                "--env",
                "APP_ENV=production",
                "--env",
                "APP_DEBUG=false",
                "--env",
                "APP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
                "--env",
                "SESSION_DRIVER=cookie",
                str(server_inertia_wasm),
            ],
            COMPARE,
        ),
        ("native-topcoat", "topcoat", [str(native_topcoat_bin), "serve", "--host", "127.0.0.1", "--port", "{PORT}"], HERE),
        (
            "server-topcoat",
            "topcoat",
            [
                str(server_bin),
                "--listen",
                "127.0.0.1:{PORT}",
                "--threads",
                threads,
                "--no-epoch",
                "--max-instance-reuse-count",
                "0",
                "--env",
                "APP_NAME=Welcome to Laravel X WASI!",
                "--env",
                "APP_URL=http://127.0.0.1:{PORT}",
                "--env",
                "APP_ENV=production",
                "--env",
                "APP_DEBUG=false",
                "--env",
                "APP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
                "--env",
                "SESSION_DRIVER=cookie",
                str(server_topcoat_wasm),
            ],
            HERE,
        ),
    ]

    rows = []
    for rnd in range(1, args.rounds + 1):
        rotated = server_specs[(rnd - 1) % len(server_specs) :] + server_specs[: (rnd - 1) % len(server_specs)]
        for name, kind, raw_cmd, cwd in rotated:
            port = find_free_port()
            cmd = [c.replace("{PORT}", str(port)) for c in raw_cmd]
            print(f"[round {rnd}/{args.rounds}] {name} on :{port}", flush=True)
            with start_server(name, cmd, port, args.server_cpus, cwd) as proc:
                if kind == "inertia":
                    endpoints = [
                        ("GET / (page)", "GET", "/", None, {}, b'"component":"Counter"'),
                        ("GET /about (page)", "GET", "/about", None, {}, b'"component":"About"'),
                        (
                            "POST increment (web)",
                            "POST",
                            "/increment",
                            b"current=41&operation_id=bench",
                            {
                                "Content-Type": "application/x-www-form-urlencoded",
                                "Sec-Fetch-Site": "same-origin",
                            },
                            b"42",
                        ),
                        (
                            "POST increment (api)",
                            "POST",
                            "/api/increment_count",
                            b"current=41&operation_id=bench",
                            {"Content-Type": "application/x-www-form-urlencoded"},
                            b"42",
                        ),
                        ("GET /api/hello", "GET", "/api/hello", None, {}, b'"Hello, World!"'),
                    ]
                else:
                    proc_path = discover_topcoat_procedure_path(port)
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=5.0) as resp:
                        home_html = resp.read().decode("utf-8", errors="replace")
                    m_script = re.search(r"/_topcoat/assets/topcoat-[0-9a-f]+\.js", home_html)
                    if not m_script:
                        raise RuntimeError(f"could not find hashed topcoat runtime script in HTML: {home_html[:400]!r}")
                    script_path = m_script.group(0)
                    verify_endpoint(
                        port,
                        "GET",
                        script_path,
                        None,
                        {},
                        b"X-XSRF-TOKEN",
                    )
                    endpoints = [
                        ("GET / (page)", "GET", "/", None, {}, script_path.encode("utf-8")),
                        ("GET /about (page)", "GET", "/about", None, {}, b"<h1>About</h1>"),
                        (
                            "POST increment (web)",
                            "POST",
                            proc_path,
                            b'[{"t":"u32","bits":32,"v":"41"}]',
                            {
                                "Content-Type": "application/json",
                                "Sec-Fetch-Site": "same-origin",
                            },
                            b"42",
                        ),
                        (
                            "POST increment (api)",
                            "POST",
                            "/api/increment_count",
                            b"current=41&operation_id=bench",
                            {"Content-Type": "application/x-www-form-urlencoded"},
                            b"42",
                        ),
                        ("GET /api/hello", "GET", "/api/hello", None, {}, b'"Hello, World!"'),
                    ]

                for ep_name, method, path, body, headers, expect in endpoints:
                    verify_endpoint(port, method, path, body, headers, expect)
                    url = f"http://127.0.0.1:{port}{path}"
                    # Warmup
                    run_oha(args.oha, args.client_cpus, url, method, body, headers, args.concurrency, args.warmup)
                    # Measure
                    res = run_oha(
                        args.oha,
                        args.client_cpus,
                        url,
                        method,
                        body,
                        headers,
                        args.concurrency,
                        args.duration,
                    )
                    status_dist = res.get("statusCodeDistribution", {})
                    error_dist = res.get("errorDistribution", {})
                    if error_dist:
                        raise RuntimeError(f"{name} {ep_name} had errors: {error_dist}")
                    if list(status_dist.keys()) != ["200"]:
                        raise RuntimeError(f"{name} {ep_name} had non-200 responses: {status_dist}")
                    rps = float(res["summary"]["requestsPerSec"])
                    p50_ms = float(res["latencyPercentiles"]["p50"]) * 1000.0
                    p99_ms = float(res["latencyPercentiles"]["p99"]) * 1000.0
                    rss_kib = read_peak_rss_kib(proc.pid)
                    rows.append(
                        {
                            "server": name,
                            "round": rnd,
                            "endpoint": ep_name,
                            "rps": round(rps, 1),
                            "p50_ms": round(p50_ms, 3),
                            "p99_ms": round(p99_ms, 3),
                            "peak_rss_kib": rss_kib,
                        }
                    )
                    print(
                        f"  {ep_name:20s} {rps:10.1f} req/s  p50={p50_ms:6.2f}ms  p99={p99_ms:6.2f}ms  rss={rss_kib/1024:.1f} MiB",
                        flush=True,
                    )

    csv_path = out_dir / "results.csv"
    with csv_path.open("w", newline="") as f:
        writer = csv.DictWriter(
            f, fieldnames=["server", "round", "endpoint", "rps", "p50_ms", "p99_ms", "peak_rss_kib"]
        )
        writer.writeheader()
        writer.writerows(rows)

    print("\n=== MEDIAN SUMMARY (across rounds) ===")
    servers_order = ["native-inertia", "native-topcoat", "server-inertia", "server-topcoat"]
    ep_order = [
        "GET / (page)",
        "GET /about (page)",
        "POST increment (web)",
        "POST increment (api)",
        "GET /api/hello",
    ]
    for ep in ep_order:
        print(f"\nEndpoint: {ep}")
        for srv in servers_order:
            matching = [r for r in rows if r["server"] == srv and r["endpoint"] == ep]
            med_rps = statistics.median(r["rps"] for r in matching)
            med_p50 = statistics.median(r["p50_ms"] for r in matching)
            med_p99 = statistics.median(r["p99_ms"] for r in matching)
            med_rss = statistics.median(r["peak_rss_kib"] for r in matching) / 1024.0
            print(
                f"  {srv:16s} {med_rps:10.1f} req/s | p50 {med_p50:6.2f} ms | p99 {med_p99:6.2f} ms | median peak RSS {med_rss:5.1f} MiB"
            )

    print("\n=== ARTIFACT SIZES ===")
    for label, path in [
        ("native-inertia", native_inertia_bin),
        ("native-topcoat", native_topcoat_bin),
        ("server-inertia (.wasm)", server_inertia_wasm),
        ("server-topcoat (.wasm)", server_topcoat_wasm),
    ]:
        print(f"  {label:24s} {path.stat().st_size / (1024*1024):.2f} MiB")


if __name__ == "__main__":
    main()
