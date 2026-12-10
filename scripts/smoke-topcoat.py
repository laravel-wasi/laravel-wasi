#!/usr/bin/env python3
"""End-to-end smoke test for Laravel-WASI + Topcoat across native, laravel-wasi-host, and laravel-wasi-server.

Verifies:
  1. SSR HTML (GET / and GET /about) with content-hashed Topcoat runtime script tag.
  2. Runtime JS delivery (/_topcoat/assets/topcoat-<hash>.js) with immutable caching and X-XSRF-TOKEN shim.
  3. Topcoat #[procedure] POST under Laravel .web() middleware:
     - same-origin Fetch Metadata (Sec-Fetch-Site: same-origin) -> 200
     - plain HTTP LAN CSRF cookie + X-XSRF-TOKEN header (no Sec-Fetch-Site) -> 200
     - cross-site POST without CSRF token -> 403
  4. Stateless .api() routes (POST /api/increment_count and GET /api/hello) -> 200.
  5. Custom host-served static assets under /_topcoat/assets/ (ETag + 304, fingerprinted immutable,
     and path-traversal rejection) on laravel-wasi-host and laravel-wasi-server.
"""

from __future__ import annotations

import argparse
import http.client
import os
import re
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
APP_KEY = "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def run(cmd: list[str], cwd: Path = ROOT, env: dict[str, str] | None = None) -> None:
    print(f"+ {' '.join(cmd)}", flush=True)
    merged = os.environ.copy()
    if env:
        merged.update(env)
    subprocess.run(cmd, cwd=cwd, env=merged, check=True)


def http_request(
    port: int,
    method: str,
    path: str,
    body: bytes | None = None,
    headers: dict[str, str] | None = None,
) -> tuple[int, dict[str, str], list[str], bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        req_headers = dict(headers or {})
        conn.request(method, path, body=body, headers=req_headers)
        resp = conn.getresponse()
        data = resp.read()
        hdrs = {k.lower(): v for k, v in resp.getheaders()}
        set_cookies = [v for k, v in resp.getheaders() if k.lower() == "set-cookie"]
        return resp.status, hdrs, set_cookies, data
    finally:
        conn.close()


def wait_ready(port: int, proc: subprocess.Popen[bytes], label: str) -> None:
    deadline = time.monotonic() + 30.0
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            out = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
            raise RuntimeError(f"{label} exited early ({proc.returncode}): {out}")
        try:
            status, _, _, _ = http_request(port, "GET", "/api/hello")
            if status == 200:
                return
        except OSError:
            pass
        time.sleep(0.1)
    raise RuntimeError(f"{label} did not become ready on port {port}")


def extract_cookies(set_cookies: list[str]) -> dict[str, str]:
    jar: dict[str, str] = {}
    for raw in set_cookies:
        pair = raw.split(";", 1)[0].strip()
        if "=" in pair:
            k, v = pair.split("=", 1)
            jar[k.strip()] = v.strip()
    return jar


def verify_target(label: str, port: int, check_custom_assets: bool) -> None:
    # 1. GET /
    status, _, set_cookies, body = http_request(port, "GET", "/")
    assert status == 200, f"[{label}] GET / expected 200, got {status}"
    html = body.decode("utf-8", errors="replace")
    m_script = re.search(r"/_topcoat/assets/topcoat-[0-9a-f]{8}\.js", html)
    assert m_script, f"[{label}] missing hashed runtime script tag in HTML: {html[:400]!r}"
    script_path = m_script.group(0)
    m_proc = re.search(r"/_topcoat/runtime/procedures/[A-Za-z0-9_-]+", html)
    assert m_proc, f"[{label}] missing procedure path in HTML: {html[:400]!r}"
    proc_path = m_proc.group(0)

    cookies = extract_cookies(set_cookies)
    assert "XSRF-TOKEN" in cookies, f"[{label}] GET / did not set XSRF-TOKEN cookie: {cookies}"

    # 2. Runtime script delivery
    status, hdrs, _, js_body = http_request(port, "GET", script_path)
    assert status == 200, f"[{label}] GET {script_path} expected 200, got {status}"
    assert "javascript" in hdrs.get("content-type", ""), f"[{label}] bad JS content-type: {hdrs}"
    assert "immutable" in hdrs.get("cache-control", ""), f"[{label}] runtime JS not immutable: {hdrs}"
    assert b"X-XSRF-TOKEN" in js_body, f"[{label}] runtime JS missing X-XSRF-TOKEN shim"

    # 3. GET /about
    status, _, _, about = http_request(port, "GET", "/about")
    assert status == 200 and b"<h1>About</h1>" in about, f"[{label}] GET /about failed: {status}"

    proc_payload = b'[{"t":"u32","bits":32,"v":"41"}]'

    # 4. Topcoat #[procedure] POST with Sec-Fetch-Site: same-origin
    status, _, _, proc_body = http_request(
        port,
        "POST",
        proc_path,
        body=proc_payload,
        headers={
            "Content-Type": "application/json",
            "Sec-Fetch-Site": "same-origin",
        },
    )
    assert status == 200 and b"42" in proc_body, (
        f"[{label}] same-origin procedure POST failed: {status} {proc_body!r}"
    )

    # 5. Plain HTTP LAN CSRF path: NO Sec-Fetch-Site, only Cookie + X-XSRF-TOKEN header
    cookie_header = "; ".join(f"{k}={v}" for k, v in cookies.items())
    xsrf_decoded = urllib.parse.unquote(cookies["XSRF-TOKEN"])
    status, _, _, lan_body = http_request(
        port,
        "POST",
        proc_path,
        body=proc_payload,
        headers={
            "Content-Type": "application/json",
            "Cookie": cookie_header,
            "X-XSRF-TOKEN": xsrf_decoded,
        },
    )
    assert status == 200 and b"42" in lan_body, (
        f"[{label}] plain HTTP LAN X-XSRF-TOKEN procedure POST failed: {status} {lan_body!r}"
    )

    # 6. Cross-site POST without CSRF token must be rejected with 403
    status, _, _, _ = http_request(
        port,
        "POST",
        proc_path,
        body=proc_payload,
        headers={
            "Content-Type": "application/json",
            "Sec-Fetch-Site": "cross-site",
        },
    )
    assert status == 403, f"[{label}] cross-site procedure POST expected 403, got {status}"

    # 7. Stateless .api() routes
    status, _, _, api_inc = http_request(
        port,
        "POST",
        "/api/increment_count",
        body=b"current=41&operation_id=smoke",
        headers={"Content-Type": "application/x-www-form-urlencoded"},
    )
    assert status == 200 and b"42" in api_inc, f"[{label}] POST /api/increment_count failed: {status}"

    status, _, _, hello = http_request(port, "GET", "/api/hello")
    assert status == 200 and b'"Hello, World!"' in hello, f"[{label}] GET /api/hello failed: {status}"

    # 8. Custom static assets under /_topcoat/assets/ (host + server)
    if check_custom_assets:
        status, hdrs, _, css_body = http_request(port, "GET", "/_topcoat/assets/app.css")
        assert status == 200 and b"color: rebeccapurple;" in css_body, (
            f"[{label}] GET /_topcoat/assets/app.css failed: {status} {css_body!r}"
        )
        assert "text/css" in hdrs.get("content-type", ""), f"[{label}] bad CSS content-type: {hdrs}"
        etag = hdrs.get("etag")
        assert etag, f"[{label}] missing ETag on /_topcoat/assets/app.css: {hdrs}"

        status, _, _, _ = http_request(
            port, "GET", "/_topcoat/assets/app.css", headers={"If-None-Match": etag}
        )
        assert status == 304, f"[{label}] If-None-Match expected 304, got {status}"

        status, hdrs, _, hashed_css = http_request(
            port, "GET", "/_topcoat/assets/app-0123456789abcdef.css"
        )
        assert status == 200 and b"font-weight: 700;" in hashed_css, (
            f"[{label}] GET /_topcoat/assets/app-0123456789abcdef.css failed: {status}"
        )
        assert "immutable" in hdrs.get("cache-control", ""), (
            f"[{label}] 16-hex Topcoat CSS not immutable: {hdrs}"
        )

        status, hdrs, _, svg_body = http_request(
            port, "GET", "/_topcoat/assets/brand%20logo-0123456789abcdef.svg"
        )
        assert status == 200 and b"<svg" in svg_body, (
            f"[{label}] escaped Topcoat SVG failed: {status} {svg_body!r}"
        )
        assert "image/svg+xml" in hdrs.get("content-type", ""), (
            f"[{label}] bad SVG content-type: {hdrs}"
        )

        status, hdrs, _, mod_body = http_request(
            port, "GET", "/_topcoat/assets/mod-0123456789abcdef.bundle"
        )
        assert status == 200 and b"export const ok" in mod_body, (
            f"[{label}] custom-extension Topcoat module failed: {status} {mod_body!r}"
        )
        assert "text/javascript" in hdrs.get("content-type", ""), (
            f"[{label}] manifest content_type ignored for .bundle: {hdrs}"
        )

        status, _, _, _ = http_request(port, "GET", "/_topcoat/assets/../secret.txt")
        assert status != 200, f"[{label}] path traversal unexpectedly returned 200"
        status, _, _, _ = http_request(port, "GET", "/_topcoat/assets/%2e%2e/secret.txt")
        assert status != 200, f"[{label}] encoded path traversal unexpectedly returned 200"

    print(f"OK [{label}] all Topcoat smoke checks passed", flush=True)


def build_artifacts(targets: set[str]) -> None:
    wasi_sdk = os.environ.get("WASI_SDK_PATH") or str(ROOT / ".wasi-sdk")
    wasi_env = {
        "CC_wasm32_wasip2": f"{wasi_sdk}/bin/clang",
        "AR_wasm32_wasip2": f"{wasi_sdk}/bin/llvm-ar",
        "CFLAGS_wasm32_wasip2": f"--sysroot={wasi_sdk}/share/wasi-sysroot",
    }
    if "native" in targets:
        run(["cargo", "build", "--release", "--manifest-path", "benchmarks/topcoat/Cargo.toml"])
    if "host" in targets:
        run(["cargo", "build", "--release", "-p", "laravel-wasi-host-core", "--bin", "laravel-wasi-host"])
        run(
            [
                "cargo",
                "build",
                "--release",
                "--target",
                "wasm32-wasip2",
                "--manifest-path",
                "benchmarks/topcoat/Cargo.toml",
            ],
            env={
                **wasi_env,
                "RUSTFLAGS": "--cfg tokio_unstable",
            },
        )
    if "server" in targets:
        run(["cargo", "build", "--release", "-p", "laravel-wasi-server", "--bin", "laravel-wasi-server"])
        run(
            [
                "cargo",
                "build",
                "--release",
                "--target",
                "wasm32-wasip2",
                "--manifest-path",
                "benchmarks/topcoat/mailbox/Cargo.toml",
            ],
            env={
                **wasi_env,
                "RUSTFLAGS": "--cfg tokio_unstable -C target-feature=+simd128 -C link-arg=--skip-wit-component",
            },
        )


def main() -> int:
    parser = argparse.ArgumentParser(description="Topcoat end-to-end smoke suite")
    parser.add_argument(
        "--targets",
        default="native,host,server",
        help="Comma-separated targets: native,host,server",
    )
    parser.add_argument("--skip-build", action="store_true", help="Reuse prebuilt binaries")
    args = parser.parse_args()
    targets = {t.strip() for t in args.targets.split(",") if t.strip()}
    unknown = targets - {"native", "host", "server"}
    if unknown:
        raise SystemExit(f"Unknown targets: {sorted(unknown)}")

    if not args.skip_build:
        build_artifacts(targets)

    with tempfile.TemporaryDirectory(prefix="laravel-wasi-topcoat-smoke-") as tmp:
        tmp_path = Path(tmp)
        (tmp_path / "secret.txt").write_text("do-not-leak\n")
        assets_dir = tmp_path / "public" / "_topcoat" / "assets"
        assets_dir.mkdir(parents=True)
        (assets_dir / "app.css").write_text("body { color: rebeccapurple; }\n")
        (assets_dir / "app-0123456789abcdef.css").write_text("h1 { font-weight: 700; }\n")
        (assets_dir / "brand logo-0123456789abcdef.svg").write_text("<svg></svg>\n")
        (assets_dir / "mod-0123456789abcdef.bundle").write_text("export const ok = 1;\n")
        (assets_dir / "manifest.toml").write_text(
            """version = 1

[[assets]]
id = 10432197580274207506
file = "mod-0123456789abcdef.bundle"
hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
content_type = "text/javascript; charset=utf-8"
"""
        )

        if "native" in targets:
            port = free_port()
            proc = subprocess.Popen(
                [
                    str(ROOT / "benchmarks/topcoat/target/release/laravel-wasi-bench-topcoat"),
                    "serve",
                    "--host",
                    "127.0.0.1",
                    "--port",
                    str(port),
                ],
                cwd=ROOT,
                env={
                    **os.environ,
                    "APP_ENV": "production",
                    "APP_DEBUG": "false",
                    "APP_URL": f"http://127.0.0.1:{port}",
                    "APP_KEY": APP_KEY,
                    "SESSION_DRIVER": "cookie",
                },
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
            )
            try:
                wait_ready(port, proc, "native")
                verify_target("native", port, check_custom_assets=False)
            finally:
                proc.terminate()
                proc.wait(timeout=5)

        if "host" in targets:
            port = free_port()
            wasm = ROOT / "benchmarks/topcoat/target/wasm32-wasip2/release/laravel-wasi-bench-topcoat.wasm"
            manifest = tmp_path / "laravel.toml"
            manifest.write_text(
                f"""[app]
name = "topcoat-smoke"
component = "{wasm}"
assets_dir = "public/_topcoat/assets"

[variables]
APP_ENV = "production"
APP_DEBUG = "false"
APP_URL = "http://127.0.0.1:{port}"
APP_KEY = "{APP_KEY}"
SESSION_DRIVER = "cookie"
"""
            )
            proc = subprocess.Popen(
                [
                    str(ROOT / "target/release/laravel-wasi-host"),
                    "--manifest",
                    str(manifest),
                    "--listen",
                    f"127.0.0.1:{port}",
                ],
                cwd=tmp_path,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
            )
            try:
                wait_ready(port, proc, "laravel-wasi-host")
                verify_target("laravel-wasi-host", port, check_custom_assets=True)
            finally:
                proc.terminate()
                proc.wait(timeout=5)

        if "server" in targets:
            port = free_port()
            wasm = (
                ROOT
                / "benchmarks/topcoat/mailbox/target/wasm32-wasip2/release/laravel_wasi_bench_topcoat_mailbox.wasm"
            )
            proc = subprocess.Popen(
                [
                    str(ROOT / "target/release/laravel-wasi-server"),
                    "--listen",
                    f"127.0.0.1:{port}",
                    "--threads",
                    "2",
                    "--assets",
                    f"/_topcoat/assets={assets_dir}",
                    "--env",
                    "APP_ENV=production",
                    "--env",
                    "APP_DEBUG=false",
                    "--env",
                    f"APP_URL=http://127.0.0.1:{port}",
                    "--env",
                    f"APP_KEY={APP_KEY}",
                    "--env",
                    "SESSION_DRIVER=cookie",
                    str(wasm),
                ],
                cwd=ROOT,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
            )
            try:
                wait_ready(port, proc, "laravel-wasi-server")
                verify_target("laravel-wasi-server", port, check_custom_assets=True)
            finally:
                proc.terminate()
                proc.wait(timeout=5)

    return 0


if __name__ == "__main__":
    sys.exit(main())
