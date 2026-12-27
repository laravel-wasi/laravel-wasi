#!/usr/bin/env python3
"""End-to-end WASI Preview 3 (wasi:http/handler@0.3) smoke test.

Builds `starter/wasip3` (using `laravel-wasi-p3`) and `laravel-wasi-host`, runs
`migrate --force` via the signed console bridge, serves the WASI 0.3 component
with instance reuse, and verifies SSR, health, SQLite persistence, static
assets, CSRF rejection, the login limit, and 24 concurrent WASI 0.3 async requests.
"""

import argparse
import concurrent.futures
import contextlib
import hashlib
import os
import pathlib
import re
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def find_wasi_sdk() -> pathlib.Path:
    for cand in [
        os.environ.get("WASI_SDK_PATH"),
        str(ROOT / ".wasi-sdk"),
        "/opt/wasi-sdk",
    ]:
        if cand:
            p = pathlib.Path(cand)
            if (p / "bin" / "clang").is_file():
                return p
            matches = sorted(p.glob("wasi-sdk-*"))
            for m in matches:
                if (m / "bin" / "clang").is_file():
                    return m
    raise SystemExit("WASI SDK not found; set WASI_SDK_PATH or run scripts/install-wasi-sdk.sh")


def run(cmd: list[str], env: dict[str, str] | None = None) -> None:
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=ROOT, env=env, check=True)


def http_req(
    url: str,
    method: str = "GET",
    headers: dict[str, str] | None = None,
    body: bytes | None = None,
) -> tuple[int, dict[str, str], bytes]:
    req = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            return resp.status, {k.lower(): v for k, v in resp.headers.items()}, resp.read()
    except urllib.error.HTTPError as e:
        return e.code, {k.lower(): v for k, v in e.headers.items()}, e.read()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--skip-build", action="store_true")
    args = parser.parse_args()

    wasm = ROOT / "starter/wasip3/target/wasm32-wasip2/release/laravel_wasi_starter_wasip3.wasm"
    host = ROOT / "target/release/laravel-wasi-host"

    if not args.skip_build:
        sdk = find_wasi_sdk()
        build_env = os.environ.copy()
        build_env["WASI_SDK_PATH"] = str(sdk)
        build_env["CC_wasm32_wasip2"] = str(sdk / "bin" / "clang")
        build_env["AR_wasm32_wasip2"] = str(sdk / "bin" / "llvm-ar")
        build_env["CFLAGS_wasm32_wasip2"] = f"--sysroot={sdk / 'share' / 'wasi-sysroot'}"
        build_env["RUSTFLAGS"] = "--cfg tokio_unstable -C target-feature=+simd128"
        run(
            [
                "cargo",
                "build",
                "--manifest-path",
                "starter/wasip3/Cargo.toml",
                "--target",
                "wasm32-wasip2",
                "--release",
            ],
            env=build_env,
        )
        run(
            [
                "cargo",
                "build",
                "--release",
                "-p",
                "laravel-wasi-host-core",
                "--bin",
                "laravel-wasi-host",
            ]
        )

    assert wasm.is_file(), f"missing WASI 0.3 component: {wasm}"
    assert host.is_file(), f"missing host binary: {host}"

    port = free_port()
    base = f"http://127.0.0.1:{port}"

    with tempfile.TemporaryDirectory(prefix="laravel-wasi-p3-smoke-") as tmp_str:
        tmp = pathlib.Path(tmp_str)
        assets_dir = tmp / "assets"
        assets_dir.mkdir()
        (assets_dir / "app-Ab12Cd34.js").write_text("console.log('wasip3');\n")

        manifest = tmp / "laravel.toml"
        manifest.write_text(
            f"""[app]
name = "starter-wasip3-smoke"
component = "{wasm}"
assets_dir = "{assets_dir}"

[database.default]
driver = "sqlite"

[variables]
APP_NAME = "Laravel WASI P3"
APP_ENV = "local"
APP_DEBUG = "false"
APP_URL = "{base}"
APP_KEY = "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
DATABASE_URL = "wasi-sqlite://default"
SESSION_DRIVER = "cookie"
CACHE_STORE = "database"
# The host has to ignore this: it doesn't write that header, so clients could choose their address.
LARAVEL_CLIENT_ADDR_HEADER = "spin-client-addr"
"""
        )

        # 1. Signed console bridge over WASI 0.3: run migrations.
        run(
            [
                str(host),
                "console",
                "--manifest",
                str(manifest),
                "--",
                "migrate",
                "--force",
            ]
        )

        # 2. Serve the WASI 0.3 component with instance reuse.
        proc = subprocess.Popen(
            [
                str(host),
                "--manifest",
                str(manifest),
                "--listen",
                f"127.0.0.1:{port}",
                "--requests-per-instance",
                "100",
                "--concurrent-per-instance",
                "16",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        try:
            for _ in range(150):
                if proc.poll() is not None:
                    raise RuntimeError(
                        f"laravel-wasi-host exited early ({proc.returncode}):\n{proc.stdout.read()}"
                    )
                try:
                    status, _, _ = http_req(f"{base}/up")
                    if status == 200:
                        break
                except Exception:
                    time.sleep(0.1)
            else:
                proc.terminate()
                out, _ = proc.communicate(timeout=5)
                raise RuntimeError(f"laravel-wasi-host did not become ready:\n{out}")

            # 3. SSR homepage + health + SQLite-backed /posts.
            status, headers, body = http_req(f"{base}/")
            assert status == 200, (status, body[:200])
            assert b"<html" in body.lower(), body[:200]
            home_html = body.decode("utf-8", errors="replace")

            status, _, body = http_req(f"{base}/posts")
            assert status == 200, (status, body[:200])

            # 4a. Static asset served by host before hitting WASI 0.3 guest.
            status, headers, body = http_req(f"{base}/build/app-Ab12Cd34.js")
            assert status == 200, status
            assert b"wasip3" in body, body
            assert "immutable" in headers.get("cache-control", ""), headers

            # 4b. Vite bundle emitted by homepage served by guest `/build/{*path}`
            # (verifies Spin 4.3+ / Wasmtime paths where host `assets_dir` doesn't hold Vite files).
            vite_match = re.search(r'src="(/build/assets/[^"]+\.js)"', home_html)
            assert vite_match, f"expected Vite JS asset URL in homepage HTML:\n{home_html[:500]}"
            vite_js_url = vite_match.group(1)
            status, headers, body = http_req(f"{base}{vite_js_url}")
            assert status == 200, (vite_js_url, status)
            assert "javascript" in headers.get("content-type", ""), headers
            assert "immutable" in headers.get("cache-control", ""), headers
            assert len(body) > 0, vite_js_url

            # 4c. Unversioned Vite manifest served by guest must NOT be marked immutable.
            status, headers, body = http_req(f"{base}/build/manifest.json")
            assert status == 200, status
            assert "no-cache" in headers.get("cache-control", ""), headers
            assert "immutable" not in headers.get("cache-control", ""), headers

            # 5. Cross-site POST rejected by Laravel CSRF middleware (403).
            status, _, _ = http_req(
                f"{base}/posts",
                method="POST",
                headers={
                    "Content-Type": "application/x-www-form-urlencoded",
                    "Sec-Fetch-Site": "cross-site",
                },
                body=b"title=blocked&body=csrf",
            )
            assert status == 403, f"expected 403 CSRF rejection, got {status}"

            # 5b. The login limit is per client, by the address the host reports in its header, which a
            # client can't choose.
            limited = [
                http_req(
                    f"{base}/login",
                    method="POST",
                    headers={
                        "Accept": "application/json",
                        "Content-Type": "application/json",
                        "Sec-Fetch-Site": "same-origin",
                        "laravel-client-addr": f"203.0.113.{attempt}:1",
                        "spin-client-addr": f"203.0.113.{attempt}:1",
                    },
                    body=b'{"email": "nobody@example.com", "password": "wrong-password"}',
                )[0]
                for attempt in range(6)
            ]
            assert limited == [422] * 5 + [429], limited
            with contextlib.closing(sqlite3.connect(tmp / ".laravel/database/default.sqlite")) as db:
                keys = [key for (key,) in db.execute("SELECT key FROM cache")]
            bucket = hashlib.sha256(b"login:5:60000:nobody@example.com|127.0.0.1").hexdigest()[:32]
            assert any(key.endswith(f"rate_limit:{bucket}") for key in keys), keys

            # 6. 24 concurrent requests over WASI 0.3 async.
            def hit(_: int) -> int:
                s, _, _ = http_req(f"{base}/up")
                return s

            with concurrent.futures.ThreadPoolExecutor(max_workers=8) as ex:
                statuses = list(ex.map(hit, range(24)))
            assert all(s == 200 for s in statuses), statuses

            print("OK [wasip3] all WASI Preview 3 smoke checks passed (console, SSR, SQLite, assets, CSRF, login limit, 24 concurrent)")
            return 0
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except Exception:
                proc.kill()


if __name__ == "__main__":
    sys.exit(main())
