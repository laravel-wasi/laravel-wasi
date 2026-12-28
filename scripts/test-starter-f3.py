#!/usr/bin/env python3
"""F3 end-to-end verification of `starter/` across host, Spin, and workerd.

Exercises the complete F3 acceptance criteria on each runtime:
  1. Run migrations inside the guest via signed `POST /__laravel/console`
  2. Register a new user (`POST /register`), storing session & queuing welcome mail
  3. Access authenticated `/dashboard` with session cookie
  4. Full posts CRUD (`POST /posts` -> `GET /posts/{id}` -> `PUT /posts/{id}` -> `DELETE /posts/{id}`)
  5. Log out (`POST /logout`), verify `/dashboard` rejects with 401, log back in (`POST /login`)
  6. Run the queue worker tick (`POST /__laravel/queue/work`) and verify the queued
     `starter.welcome_email` job ran (`processed >= 1`, `failed == 0`).
  7. Guess a password until the login limit answers 429
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import http.client
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
APP_KEY_RAW = b"\x11" * 32
APP_KEY = "base64:" + base64.b64encode(APP_KEY_RAW).decode("ascii")
DERIVATION = b"laravel-wasi:internal-route:v1"


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def derive_signing_key(app_key_raw: bytes) -> bytes:
    return hmac.new(app_key_raw, DERIVATION, hashlib.sha256).digest()


def sign_headers(method: str, target: str, body: bytes) -> dict[str, str]:
    key = derive_signing_key(APP_KEY_RAW)
    ts = str(int(time.time()))
    nonce = secrets.token_hex(16)
    body_hash = hashlib.sha256(body).hexdigest()
    canonical = f"{method.upper()}\n{target}\n{ts}\n{nonce}\n{body_hash}".encode("utf-8")
    sig = hmac.new(key, canonical, hashlib.sha256).hexdigest()
    return {
        "x-laravel-wasi-timestamp": ts,
        "x-laravel-wasi-nonce": nonce,
        "x-laravel-wasi-signature": f"v1={sig}",
        "content-type": "application/json",
    }


def wait_ready(port: int, path: str = "/up", timeout_s: float = 30.0) -> None:
    deadline = time.monotonic() + timeout_s
    last_err: Exception | None = None
    while time.monotonic() < deadline:
        try:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2.0)
            conn.request("GET", path)
            resp = conn.getresponse()
            resp.read()
            conn.close()
            if resp.status < 500:
                return
        except Exception as err:  # noqa: BLE001
            last_err = err
        time.sleep(0.1)
    raise RuntimeError(f"server on 127.0.0.1:{port}{path} did not become ready ({last_err})")


class Client:
    def __init__(self, port: int) -> None:
        self.port = port
        self.cookies: dict[str, str] = {}

    def _update_cookies(self, headers: list[tuple[str, str]]) -> None:
        for name, val in headers:
            if name.lower() == "set-cookie":
                pair = val.split(";", 1)[0].strip()
                if "=" in pair:
                    k, v = pair.split("=", 1)
                    if v == "" or "max-age=0" in val.lower():
                        self.cookies.pop(k, None)
                    else:
                        self.cookies[k] = v

    def _cookie_header(self) -> str:
        return "; ".join(f"{k}={v}" for k, v in self.cookies.items())

    def request(
        self,
        method: str,
        path: str,
        *,
        json_body: Any | None = None,
        headers: dict[str, str] | None = None,
        signed: bool = False,
    ) -> tuple[int, dict[str, str], bytes]:
        body = b""
        req_headers: dict[str, str] = {}
        if json_body is not None:
            body = json.dumps(json_body).encode("utf-8")
            req_headers["content-type"] = "application/json"
        if signed:
            req_headers.update(sign_headers(method, path, body))
        if self.cookies and not signed:
            req_headers["cookie"] = self._cookie_header()
            if "XSRF-TOKEN" in self.cookies:
                req_headers["x-xsrf-token"] = urllib.parse.unquote(self.cookies["XSRF-TOKEN"])
        if headers:
            req_headers.update(headers)

        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=15.0)
        conn.request(method, path, body=body if body else None, headers=req_headers)
        resp = conn.getresponse()
        raw = resp.read()
        raw_headers = resp.getheaders()
        conn.close()
        self._update_cookies(raw_headers)
        hdr_map = {k.lower(): v for k, v in raw_headers}
        return resp.status, hdr_map, raw


def run_f3_flow(target: str, port: int, *, run_console_migrate: bool = True) -> None:
    client = Client(port)

    # 0. Health check
    status, _, _ = client.request("GET", "/up")
    assert status == 200, f"[{target}] GET /up expected 200, got {status}"

    # 1. Run migrations via signed console bridge (NDJSON stream ending with exit frame)
    if run_console_migrate:
        status, _, raw = client.request(
            "POST",
            "/__laravel/console",
            json_body={"argv": ["migrate", "--force"]},
            signed=True,
        )
        assert status == 200, f"[{target}] migrate failed: status={status} body={raw!r}"
        frames = [json.loads(line) for line in raw.decode("utf-8").splitlines() if line.strip()]
        exit_frame = next((f for f in reversed(frames) if "exit" in f or "exit_code" in f), None)
        assert exit_frame is not None, f"[{target}] migrate missing exit frame: {frames}"
        exit_code = exit_frame.get("exit", exit_frame.get("exit_code"))
        assert exit_code == 0, f"[{target}] migrate non-zero: {frames}"

    # 2. Seed CSRF cookie via GET /register
    status, _, _ = client.request("GET", "/register")
    assert status == 200, f"[{target}] GET /register expected 200, got {status}"

    # 3. Register new user (creates user, logs in, dispatches SendWelcomeEmail)
    email = f"ada-{target}@example.com"
    status, hdrs, raw = client.request(
        "POST",
        "/register",
        json_body={
            "name": "Ada Lovelace",
            "email": email,
            "password": "secret-password",
        },
    )
    assert status in (302, 303), f"[{target}] POST /register expected redirect, got {status}: {raw!r}"
    assert hdrs.get("location") == "/dashboard", f"[{target}] unexpected location: {hdrs.get('location')}"

    # 4. Authenticated /dashboard
    status, _, raw = client.request("GET", "/dashboard")
    assert status == 200, f"[{target}] GET /dashboard expected 200, got {status}: {raw!r}"

    # 5. Posts CRUD: create, read, list, update, delete
    status, _, raw = client.request(
        "POST",
        "/posts",
        json_body={"title": f"First {target} post", "body": "Hello from F3"},
    )
    assert status == 201, f"[{target}] POST /posts expected 201, got {status}: {raw!r}"
    post = json.loads(raw)
    post_id = post["id"]

    status, _, raw = client.request("GET", f"/posts/{post_id}")
    assert status == 200, f"[{target}] GET /posts/{post_id} expected 200, got {status}"
    assert json.loads(raw)["title"] == f"First {target} post"

    status, _, raw = client.request(
        "PUT",
        f"/posts/{post_id}",
        json_body={"title": f"Updated {target} post", "body": "Edited body"},
    )
    assert status == 200, f"[{target}] PUT /posts/{post_id} expected 200, got {status}: {raw!r}"
    assert json.loads(raw)["title"] == f"Updated {target} post"

    status, _, raw = client.request("DELETE", f"/posts/{post_id}")
    assert status == 204, f"[{target}] DELETE /posts/{post_id} expected 204, got {status}: {raw!r}"

    # 6. Logout -> /dashboard unauthorized -> Login -> /dashboard ok
    status, hdrs, raw = client.request("POST", "/logout")
    assert status in (302, 303), f"[{target}] POST /logout expected redirect, got {status}: {raw!r}"

    status, _, _ = client.request("GET", "/dashboard")
    assert status == 401, f"[{target}] GET /dashboard after logout expected 401, got {status}"

    status, _, _ = client.request("GET", "/login")
    assert status == 200, f"[{target}] GET /login expected 200, got {status}"

    status, hdrs, raw = client.request(
        "POST",
        "/login",
        json_body={"email": email, "password": "secret-password"},
    )
    assert status in (302, 303), f"[{target}] POST /login expected redirect, got {status}: {raw!r}"
    assert hdrs.get("location") == "/dashboard"

    status, _, _ = client.request("GET", "/dashboard")
    assert status == 200, f"[{target}] GET /dashboard after login expected 200, got {status}"

    # 7. Process queued welcome email via signed queue worker bridge
    status, _, raw = client.request(
        "POST",
        "/__laravel/queue/work",
        json_body={},
        signed=True,
    )
    assert status == 200, f"[{target}] POST /__laravel/queue/work expected 200, got {status}: {raw!r}"
    report = json.loads(raw)
    assert report.get("processed", 0) >= 1, f"[{target}] expected >= 1 queued mail job processed, got {report}"
    assert report.get("failed", 0) == 0, f"[{target}] unexpected failed jobs: {report}"

    # 8. Guessing passwords is stopped after five tries a minute, counted across instances
    wrong = {"email": f"nobody-{target}@example.com", "password": "wrong-password"}
    guesser = Client(port)
    guesser.request("GET", "/login")
    statuses = [
        guesser.request("POST", "/login", json_body=wrong, headers={"accept": "application/json"})[0] for _ in range(6)
    ]
    assert statuses == [422] * 5 + [429], f"[{target}] expected the sixth login to be limited, got {statuses}"

    print(f"F3 [{target}] PASS (migrate, register, dashboard, posts CRUD, logout/login, queued welcome mail processed={report['processed']}, login limit)")


def find_host_bin() -> Path:
    for profile in ("release", "debug"):
        p = ROOT / f"target/{profile}/laravel-wasi-host"
        if p.is_file():
            return p
    raise FileNotFoundError("laravel-wasi-host binary not found; build it first")


def find_spin_bin() -> str:
    found = shutil.which("spin")
    if found:
        return found
    for candidate in (ROOT / ".spin/spin", Path.home() / ".local/bin/spin"):
        if candidate.is_file():
            return str(candidate)
    raise FileNotFoundError("spin binary not found on PATH")


def find_npx_bin() -> str:
    found = shutil.which("npx")
    if found:
        return found
    raise FileNotFoundError("npx binary not found on PATH")


def run_host() -> None:
    port = free_port()
    host_bin = find_host_bin()
    tmpdir = Path(tempfile.mkdtemp(prefix="f3-host-"))
    try:
        # Copy manifest into temp dir so SQLite state is isolated per run.
        starter_wasm = (ROOT / "starter/target/wasm32-wasip2/release/laravel-wasi-starter.wasm").resolve()
        assets_dir = (ROOT / "starter/public/build").resolve()
        manifest = tmpdir / "laravel.toml"
        manifest.write_text(
            f"""[app]
name = "laravel-wasi-starter"
component = "{starter_wasm}"
assets_dir = "{assets_dir}"

[database.default]
driver = "sqlite"

[variables]
APP_NAME = "Laravel WASI Starter"
APP_ENV = "testing"
APP_DEBUG = "false"
APP_KEY = {{ env = "APP_KEY", secret = true }}
SESSION_DRIVER = "database"
CACHE_STORE = "database"
QUEUE_CONNECTION = "database"
MAIL_MAILER = "log"
DATABASE_URL = "wasi-sqlite://default"
""",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["APP_KEY"] = APP_KEY
        proc = subprocess.Popen(
            [str(host_bin), "--manifest", str(manifest), "--listen", f"127.0.0.1:{port}"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
        )
        try:
            wait_ready(port)
            run_f3_flow("host", port)
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
    finally:
        shutil.rmtree(tmpdir, ignore_errors=True)


def run_spin() -> None:
    port = free_port()
    spin_bin = find_spin_bin()
    tmpdir = Path(tempfile.mkdtemp(prefix="f3-spin-"))
    try:
        starter_wasm = (ROOT / "starter/target/wasm32-wasip2/release/laravel-wasi-starter.wasm").resolve()
        assets_dir = (ROOT / "starter/public/build").resolve()
        os.symlink(assets_dir, tmpdir / "build")
        spin_toml = tmpdir / "spin.toml"
        spin_toml.write_text(
            f"""spin_manifest_version = 2

[application]
name = "laravel-wasi-starter"
version = "0.1.0"

[[trigger.http]]
route = "/..."
component = "app"

[component.app]
source = "{starter_wasm}"
sqlite_databases = ["default"]
files = [{{ source = "build", destination = "/build" }}]

[component.app.environment]
LARAVEL_CLIENT_ADDR_HEADER = "spin-client-addr"
APP_NAME = "Laravel WASI Starter"
APP_ENV = "testing"
APP_DEBUG = "false"
APP_KEY = "{APP_KEY}"
DATABASE_URL = "wasi-sqlite://default"
SESSION_DRIVER = "database"
CACHE_STORE = "database"
QUEUE_CONNECTION = "database"
MAIL_MAILER = "log"
""",
            encoding="utf-8",
        )
        proc = subprocess.Popen(
            [
                spin_bin,
                "up",
                "--from",
                str(spin_toml),
                "--listen",
                f"127.0.0.1:{port}",
                "--state-dir",
                str(tmpdir / "state"),
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        try:
            wait_ready(port)
            run_f3_flow("spin", port)
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
    finally:
        shutil.rmtree(tmpdir, ignore_errors=True)


def run_workerd() -> None:
    port = free_port()
    inspector_port = free_port()
    npx_bin = find_npx_bin()
    workers_dir = ROOT / "starter/workers"
    tmpdir = Path(tempfile.mkdtemp(prefix="f3-workerd-"))
    dev_vars = workers_dir / ".dev.vars"
    had_dev_vars = dev_vars.exists()
    prev_dev_vars = dev_vars.read_text(encoding="utf-8") if had_dev_vars else None
    try:
        dev_vars.write_text(
            f"APP_KEY={APP_KEY}\nAPP_ENV=testing\n",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["WRANGLER_SEND_METRICS"] = "false"
        # Use a temporary config without [build] so wrangler dev reuses the prebuilt bundle.
        cfg = tmpdir / "wrangler.toml"
        persist_dir = tmpdir / "persist"
        cfg.write_text(
            f"""name = "laravel-wasi-starter"
main = "{(workers_dir / 'build/index.js').resolve()}"
compatibility_date = "2026-11-01"

[assets]
directory = "{(ROOT / 'starter/public').resolve()}"

[[d1_databases]]
binding = "DB"
database_name = "laravel-wasi-starter"
database_id = "00000000-0000-0000-0000-000000000000"
migrations_dir = "{(workers_dir / 'migrations').resolve()}"

[vars]
APP_NAME = "Laravel WASI Starter"
APP_ENV = "testing"
APP_DEBUG = "false"
APP_KEY = "{APP_KEY}"
DATABASE_URL = "d1://DB"
SESSION_DRIVER = "database"
CACHE_STORE = "database"
QUEUE_CONNECTION = "database"
MAIL_MAILER = "log"
LOG_FORMAT = "json"
""",
            encoding="utf-8",
        )
        subprocess.run(
            [
                npx_bin,
                "wrangler",
                "d1",
                "migrations",
                "apply",
                "laravel-wasi-starter",
                "--local",
                "--config",
                str(cfg),
                "--persist-to",
                str(persist_dir),
            ],
            cwd=str(workers_dir),
            env=env,
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        proc = subprocess.Popen(
            [
                npx_bin,
                "wrangler",
                "dev",
                "--config",
                str(cfg),
                "--local",
                "--port",
                str(port),
                "--inspector-port",
                str(inspector_port),
                "--persist-to",
                str(persist_dir),
            ],
            cwd=str(workers_dir),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
        )
        try:
            wait_ready(port, timeout_s=45.0)
            run_f3_flow("workerd", port, run_console_migrate=False)
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
    finally:
        if had_dev_vars and prev_dev_vars is not None:
            dev_vars.write_text(prev_dev_vars, encoding="utf-8")
        elif dev_vars.exists():
            dev_vars.unlink()
        shutil.rmtree(tmpdir, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="F3 starter end-to-end test across host, Spin, and workerd.")
    parser.add_argument(
        "--targets",
        default="host,spin,workerd",
        help="Comma-separated targets to test (default: host,spin,workerd)",
    )
    args = parser.parse_args()
    runners = {
        "host": run_host,
        "spin": run_spin,
        "workerd": run_workerd,
    }
    for name in [t.strip() for t in args.targets.split(",") if t.strip()]:
        if name not in runners:
            print(f"error: unknown target `{name}`", file=sys.stderr)
            return 2
        runners[name]()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
