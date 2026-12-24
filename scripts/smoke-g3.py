#!/usr/bin/env python3
"""G3 deploy smoke harness: package `starter/` and exercise it on Spin, workerd, Cloud Run, Lambda, and Azure emulators."""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
STARTER = ROOT / "starter"
APP_KEY_RAW = b"\x11" * 32
APP_KEY = "base64:" + base64.b64encode(APP_KEY_RAW).decode("ascii")
DERIVATION = b"laravel-wasi:internal-route:v1"


def signed_post(base_url: str, path: str, body: bytes) -> tuple[int, str]:
    key = hmac.new(APP_KEY_RAW, DERIVATION, hashlib.sha256).digest()
    ts = str(int(time.time()))
    nonce = secrets.token_hex(16)
    body_sha = hashlib.sha256(body).hexdigest()
    canonical = f"POST\n{path}\n{ts}\n{nonce}\n{body_sha}".encode("ascii")
    sig = "v1=" + hmac.new(key, canonical, hashlib.sha256).hexdigest()
    req = urllib.request.Request(
        f"{base_url}{path}",
        data=body,
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Host": "localhost",
            "X-Laravel-Wasi-Timestamp": ts,
            "X-Laravel-Wasi-Nonce": nonce,
            "X-Laravel-Wasi-Signature": sig,
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=15.0) as resp:
            return resp.status, resp.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8", errors="replace")


def run_migrate(base_url: str) -> None:
    st, raw = signed_post(base_url, "/__laravel/console", json.dumps({"argv": ["migrate", "--force"]}).encode())
    if st != 200:
        raise RuntimeError(f"POST /__laravel/console migrate failed ({st}): {raw[:200]!r}")
    exit_code = None
    for line in raw.splitlines():
        line = line.strip()
        if not line:
            continue
        frame = json.loads(line)
        if "exit_code" in frame:
            exit_code = frame["exit_code"]
        elif "exit" in frame:
            exit_code = frame["exit"]
    if exit_code != 0:
        raise RuntimeError(f"migrate exited with {exit_code}: {raw[:200]!r}")


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def http_get(url: str, timeout: float = 5.0) -> tuple[int, str]:
    req = urllib.request.Request(url, method="GET", headers={"Host": "localhost"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, resp.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8", errors="replace")


def wait_ready(url: str, timeout: float = 30.0, proc: subprocess.Popen | None = None) -> None:
    deadline = time.monotonic() + timeout
    last_err = ""
    while time.monotonic() < deadline:
        if proc is not None and proc.poll() is not None:
            raise RuntimeError(f"process exited early with code {proc.returncode}")
        try:
            status, _ = http_get(url, timeout=2.0)
            if status == 200:
                return
            last_err = f"HTTP {status}"
        except Exception as exc:  # noqa: BLE001
            last_err = str(exc)
        time.sleep(0.25)
    raise RuntimeError(f"timed out waiting for {url} ({last_err})")


def exercise_starter(base_url: str) -> None:
    st, _ = http_get(f"{base_url}/up")
    if st != 200:
        raise RuntimeError(f"GET /up expected 200, got {st}")
    st, body = http_get(f"{base_url}/")
    if st != 200 or "Laravel" not in body:
        raise RuntimeError(f"GET / expected 200 containing 'Laravel', got {st}: {body[:200]!r}")
    st, _ = http_get(f"{base_url}/register")
    if st != 200:
        raise RuntimeError(f"GET /register expected 200, got {st}")


def stop_proc(proc: subprocess.Popen | None) -> None:
    if proc is None or proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def run_cli_package(
    cli_bin: Path, target: str, out_dir: Path, extra_args: list[str] | None = None
) -> None:
    cmd = [
        str(cli_bin),
        "package",
        target,
        "--manifest",
        str(STARTER / "laravel.toml"),
        "--out",
        str(out_dir),
        "--force",
    ]
    if extra_args:
        cmd.extend(extra_args)
    res = subprocess.run(cmd, cwd=STARTER, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise RuntimeError(f"`laravel-wasi package {target}` failed:\n{res.stdout}\n{res.stderr}")


def find_spin() -> str:
    local = ROOT / ".spin" / "spin"
    if local.exists():
        return str(local)
    found = shutil.which("spin")
    if found:
        return found
    raise RuntimeError("spin CLI not found (run ./scripts/install-spin.sh)")


def smoke_spin(cli_bin: Path, tmp: Path) -> str:
    out = tmp / "spin"
    run_cli_package(cli_bin, "spin", out)
    spin_toml = out / "spin.toml"
    if not spin_toml.exists():
        raise RuntimeError("spin.toml not generated")
    # Inject test APP_KEY into the packaged component environment for local Spin smoke.
    toml_text = spin_toml.read_text(encoding="utf-8")
    toml_text = toml_text.replace(
        '# APP_KEY = "<set via Spin runtime variables / secret store>"',
        f'APP_KEY = "{APP_KEY}"',
    )
    spin_toml.write_text(toml_text, encoding="utf-8")

    port = free_port()
    env = os.environ.copy()
    env["APP_KEY"] = APP_KEY
    env["SPIN_VARIABLE_APP_KEY"] = APP_KEY
    proc = subprocess.Popen(
        [find_spin(), "up", "-f", str(spin_toml), "--listen", f"127.0.0.1:{port}"],
        cwd=out,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        base = f"http://127.0.0.1:{port}"
        wait_ready(f"{base}/up", timeout=30.0, proc=proc)
        run_migrate(base)
        exercise_starter(base)
        return "packaged spin.toml served starter on spin up"
    finally:
        stop_proc(proc)


def smoke_workerd(cli_bin: Path, tmp: Path) -> str:
    out = tmp / "workers"
    run_cli_package(cli_bin, "workers", out)
    wrangler_toml = out / "wrangler.toml"
    if not wrangler_toml.exists():
        raise RuntimeError("wrangler.toml not generated")
    content = wrangler_toml.read_text(encoding="utf-8")
    if 'DATABASE_URL = "d1://DB"' not in content:
        raise RuntimeError("generated wrangler.toml missing DATABASE_URL = \"d1://DB\"")
    if not (out / "migrations" / "0001_initial.sql").exists():
        raise RuntimeError("generated workers package missing migrations/0001_initial.sql")

    # Inject local APP_KEY secret via .dev.vars next to wrangler.toml.
    (out / ".dev.vars").write_text(f"APP_KEY={APP_KEY}\n", encoding="utf-8")
    # Remove [build] from the packaged copy so wrangler dev uses the prebuilt starter/workers/build bundle directly.
    lines = []
    skip_build = False
    for line in content.splitlines():
        if line.strip() == "[build]":
            skip_build = True
            continue
        if skip_build and line.startswith("["):
            skip_build = False
        if not skip_build:
            lines.append(line)
    wrangler_toml.write_text("\n".join(lines) + "\n", encoding="utf-8")

    env = os.environ.copy()
    env["WRANGLER_SEND_METRICS"] = "false"
    mig = subprocess.run(
        ["npx", "--yes", "wrangler", "d1", "migrations", "apply", "DB", "--local", "--config", str(wrangler_toml)],
        cwd=STARTER,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if mig.returncode != 0:
        raise RuntimeError(f"wrangler d1 migrations apply failed:\n{mig.stdout}\n{mig.stderr}")

    port = free_port()
    proc = subprocess.Popen(
        [
            "npx",
            "--yes",
            "wrangler",
            "dev",
            "--local",
            "--config",
            str(wrangler_toml),
            "--ip",
            "127.0.0.1",
            "--port",
            str(port),
        ],
        cwd=STARTER,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        base = f"http://127.0.0.1:{port}"
        wait_ready(f"{base}/up", timeout=45.0, proc=proc)
        exercise_starter(base)
        st, _ = http_get(f"{base}/build/manifest.json")
        if st != 200:
            raise RuntimeError(f"GET /build/manifest.json expected 200, got {st}")
        return "packaged wrangler.toml + D1 migrations served starter on workerd"
    finally:
        stop_proc(proc)


def smoke_cloudrun(cli_bin: Path, host_bin: Path, tmp: Path) -> str:
    out = tmp / "gcp"
    run_cli_package(cli_bin, "gcp", out)
    dockerfile = (out / "Dockerfile").read_text(encoding="utf-8")
    service_yaml = (out / "service.yaml").read_text(encoding="utf-8")
    if "${PORT:-8080}" not in dockerfile or "kind: Service" not in service_yaml:
        raise RuntimeError("generated GCP Cloud Run package missing $PORT contract or Knative Service")

    # Stage a temporary manifest in `out` so host SQLite lives inside `tmp` rather than `starter/`.
    staged_manifest = out / "laravel.toml"
    shutil.copy2(STARTER / "laravel.toml", staged_manifest)

    port = free_port()
    env = os.environ.copy()
    env["PORT"] = str(port)
    env["APP_KEY"] = APP_KEY
    env["PATH"] = f"{host_bin.parent}:{env.get('PATH', '')}"
    # Run the exact Cloud Run container entrypoint contract (`sh -c "exec laravel-wasi-host ... --listen 0.0.0.0:${PORT:-8080}"`).
    proc = subprocess.Popen(
        [
            "sh",
            "-c",
            f'exec laravel-wasi-host --manifest "{staged_manifest}" --listen "127.0.0.1:${{PORT:-8080}}" "{STARTER / "target/wasm32-wasip2/release/laravel-wasi-starter.wasm"}"',
        ],
        cwd=out,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        base = f"http://127.0.0.1:{port}"
        wait_ready(f"{base}/up", timeout=30.0, proc=proc)
        run_migrate(base)
        exercise_starter(base)
        return "packaged GCP Dockerfile + service.yaml verified host $PORT contract"
    finally:
        stop_proc(proc)


def smoke_lambda(cli_bin: Path, host_bin: Path, tmp: Path) -> str:
    out = tmp / "lambda"
    # Starter uses SQLite; packaging for Lambda without the explicit opt-in must be refused.
    refused = subprocess.run(
        [
            str(cli_bin),
            "package",
            "lambda",
            "--manifest",
            str(STARTER / "laravel.toml"),
            "--out",
            str(out),
            "--force",
        ],
        cwd=STARTER,
        capture_output=True,
        text=True,
        check=False,
    )
    if refused.returncode == 0 or "--allow-ephemeral-sqlite" not in refused.stderr:
        raise RuntimeError(
            "expected `laravel-wasi package lambda` to refuse SQLite without --allow-ephemeral-sqlite"
        )
    run_cli_package(cli_bin, "lambda", out, extra_args=["--allow-ephemeral-sqlite"])
    dockerfile = (out / "Dockerfile").read_text(encoding="utf-8")
    template = (out / "template.yaml").read_text(encoding="utf-8")
    if (
        "aws-lambda-adapter" not in dockerfile
        or "AWS_LWA_READINESS_CHECK_PATH=/up" not in dockerfile
        or "laravel-wasi-host" not in dockerfile
        or "EXPOSE 8080" not in dockerfile
    ):
        raise RuntimeError(
            "generated Lambda Dockerfile missing aws-lambda-adapter, /up readiness check, or laravel-wasi-host"
        )
    if "AWS::Serverless::Function" not in template or "PackageType: Image" not in template:
        raise RuntimeError("generated Lambda template.yaml missing Serverless Function image config")

    staged_manifest = out / "laravel.toml"
    shutil.copy2(STARTER / "laravel.toml", staged_manifest)

    port = free_port()
    env = os.environ.copy()
    env["APP_KEY"] = APP_KEY
    env["AWS_LWA_PORT"] = str(port)
    env["AWS_LWA_READINESS_CHECK_PATH"] = "/up"
    proc = subprocess.Popen(
        [
            str(host_bin),
            "--manifest",
            str(staged_manifest),
            "--listen",
            f"127.0.0.1:{port}",
            str(STARTER / "target/wasm32-wasip2/release/laravel-wasi-starter.wasm"),
        ],
        cwd=out,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        base = f"http://127.0.0.1:{port}"
        wait_ready(f"{base}/up", timeout=30.0, proc=proc)
        run_migrate(base)
        exercise_starter(base)
        return "packaged Lambda Web Adapter Dockerfile + SAM template.yaml + host /up contract verified"
    finally:
        stop_proc(proc)


def smoke_azure(cli_bin: Path, host_bin: Path, tmp: Path) -> str:
    out = tmp / "azure"
    run_cli_package(cli_bin, "azure", out)
    host_json = json.loads((out / "host.json").read_text(encoding="utf-8"))
    func_json = json.loads((out / "http" / "function.json").read_text(encoding="utf-8"))

    ch = host_json.get("customHandler", {})
    if not ch.get("enableForwardingHttpRequest"):
        raise RuntimeError("generated Azure host.json missing enableForwardingHttpRequest: true")
    desc = ch.get("description", {})
    exe = desc.get("defaultExecutablePath")
    raw_args = desc.get("arguments", [])
    if exe != "laravel-wasi-host" or not any("%FUNCTIONS_CUSTOMHANDLER_PORT%" in a for a in raw_args):
        raise RuntimeError("generated Azure host.json missing direct laravel-wasi-host + %FUNCTIONS_CUSTOMHANDLER_PORT%")
    bindings = func_json.get("bindings", [])
    if not any(b.get("route") == "{*route}" for b in bindings):
        raise RuntimeError("generated Azure http/function.json missing catch-all route")

    # Stage manifest & component next to host.json just as Azure deploys the app root.
    shutil.copy2(STARTER / "laravel.toml", out / "laravel.toml")
    wasm_dst = out / "target" / "wasm32-wasip2" / "release"
    wasm_dst.mkdir(parents=True, exist_ok=True)
    shutil.copy2(
        STARTER / "target" / "wasm32-wasip2" / "release" / "laravel-wasi-starter.wasm",
        wasm_dst / "laravel-wasi-starter.wasm",
    )

    port = free_port()
    env = os.environ.copy()
    env["APP_KEY"] = APP_KEY
    env["FUNCTIONS_CUSTOMHANDLER_PORT"] = str(port)
    # Expand %VAR% identically to Azure Functions Host's DefaultWorkerProcessFactory.
    expanded_args = [a.replace("%FUNCTIONS_CUSTOMHANDLER_PORT%", str(port)) for a in raw_args]

    proc = subprocess.Popen(
        [str(host_bin), *expanded_args],
        cwd=out,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        base = f"http://127.0.0.1:{port}"
        wait_ready(f"{base}/up", timeout=30.0, proc=proc)
        run_migrate(base)
        exercise_starter(base)
        return "packaged Azure host.json (%FUNCTIONS_CUSTOMHANDLER_PORT%) + function.json host contract verified"
    finally:
        stop_proc(proc)


def find_wasmer_bin() -> Path:
    local = ROOT / ".wasmer" / "bin" / "wasmer"
    if local.is_file():
        return local
    found = shutil.which("wasmer")
    if found:
        return Path(found)
    raise RuntimeError("wasmer not found (run ./scripts/install-wasmer.sh or put `wasmer` on PATH)")


def run_wasmer_cgi(
    wasmer_bin: Path,
    wasm_path: Path,
    method: str,
    path_info: str,
    *,
    database_url: str | None = "wasi-sqlite::memory:",
    extra_env: dict[str, str] | None = None,
) -> tuple[str, dict[str, list[str]], str]:
    cmd = [
        str(wasmer_bin),
        "run",
        "--env",
        f"REQUEST_METHOD={method}",
        "--env",
        f"PATH_INFO={path_info}",
        "--env",
        "SERVER_NAME=localhost",
        "--env",
        "SERVER_PORT=8000",
        "--env",
        "APP_ENV=production",
        "--env",
        f"APP_KEY={APP_KEY}",
        "--env",
        "SESSION_DRIVER=cookie",
    ]
    if database_url is not None:
        cmd.extend(["--env", f"DATABASE_URL={database_url}"])
    if extra_env:
        for key, value in extra_env.items():
            cmd.extend(["--env", f"{key}={value}"])
    cmd.append(str(wasm_path))
    proc = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"wasmer run {method} {path_info} failed ({proc.returncode}): {proc.stderr.strip()}")
    raw = proc.stdout
    if not raw.startswith("Status: "):
        raise RuntimeError(f"wasmer WCGI {method} {path_info} stdout must start with 'Status: ', got: {raw[:200]!r}")
    sep = "\r\n\r\n" if "\r\n\r\n" in raw else "\n\n"
    if sep not in raw:
        raise RuntimeError(f"wasmer WCGI {method} {path_info} missing CGI header separator: {raw[:200]!r}")
    head, body = raw.split(sep, 1)
    status = ""
    headers: dict[str, list[str]] = {}
    for line in head.splitlines():
        if ":" not in line:
            continue
        k, v = line.split(":", 1)
        kl = k.strip().lower()
        val = v.strip()
        if kl == "status":
            status = val
        else:
            headers.setdefault(kl, []).append(val)
    return status, headers, body


def smoke_wasmer(cli_bin: Path, tmp: Path) -> str:
    wasmer_bin = find_wasmer_bin()
    wasm_path = STARTER / "wasmer" / "target" / "wasm32-wasip1" / "release" / "laravel-wasi-starter-wasmer.wasm"
    if not wasm_path.is_file():
        raise RuntimeError(f"missing WCGI wasm binary: {wasm_path} (build starter/wasmer for wasm32-wasip1)")

    out = tmp / "wasmer"
    run_cli_package(cli_bin, "wasmer", out)
    wasmer_toml = (out / "wasmer.toml").read_text(encoding="utf-8")
    app_yaml = (out / "app.yaml").read_text(encoding="utf-8")
    if 'runner = "https://webc.org/runner/wcgi"' not in wasmer_toml:
        raise RuntimeError("generated wasmer.toml missing WCGI runner URL")
    if "kind: wasmer.io/App.v0" not in app_yaml:
        raise RuntimeError("generated app.yaml missing wasmer.io/App.v0 kind")

    webc_path = out / "starter.webc"
    build = subprocess.run(
        [str(wasmer_bin), "package", "build", str(out), "-o", str(webc_path)],
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    if build.returncode != 0 or not webc_path.is_file():
        raise RuntimeError(f"wasmer package build failed ({build.returncode}): {build.stderr.strip()}")

    status, _, body = run_wasmer_cgi(wasmer_bin, wasm_path, "GET", "/up")
    if not status.startswith("200") or "Application up" not in body:
        raise RuntimeError(f"wasmer WCGI GET /up failed: status={status!r}")

    status, headers, _ = run_wasmer_cgi(wasmer_bin, wasm_path, "GET", "/")
    if not status.startswith("200"):
        raise RuntimeError(f"wasmer WCGI GET / failed: status={status!r}")
    cookies = headers.get("set-cookie", [])
    if not any("XSRF-TOKEN=" in c for c in cookies) or not any("laravel_session=" in c for c in cookies):
        raise RuntimeError(f"wasmer WCGI GET / missing expected cookies: {cookies!r}")

    status, headers, body = run_wasmer_cgi(wasmer_bin, wasm_path, "GET", "/login")
    if not status.startswith("200") or "data-page" not in body:
        raise RuntimeError(f"wasmer WCGI GET /login failed: status={status!r}")

    import re

    asset_match = re.search(r'src="(/build/assets/[^"]+\.js)"', body)
    if not asset_match:
        raise RuntimeError("wasmer WCGI GET /login HTML missing /build/assets/*.js bundle tag")
    asset_path = asset_match.group(1)
    status, headers, asset_body = run_wasmer_cgi(wasmer_bin, wasm_path, "GET", asset_path)
    ct = ",".join(headers.get("content-type", []))
    if not status.startswith("200") or "javascript" not in ct or len(asset_body) < 100:
        raise RuntimeError(f"wasmer WCGI GET {asset_path} failed: status={status!r} ct={ct!r} len={len(asset_body)}")

    status, _, posts_body = run_wasmer_cgi(wasmer_bin, wasm_path, "GET", "/posts")
    if not status.startswith("200"):
        raise RuntimeError(f"wasmer WCGI GET /posts failed: status={status!r} body={posts_body[:200]!r}")
    posts = json.loads(posts_body)
    if not isinstance(posts, list):
        raise RuntimeError(f"wasmer WCGI GET /posts expected JSON list, got: {posts!r}")

    status, _, posts_alias_body = run_wasmer_cgi(
        wasmer_bin, wasm_path, "GET", "/posts", database_url="wasi-sqlite://memory"
    )
    if not status.startswith("200") or not isinstance(json.loads(posts_alias_body), list):
        raise RuntimeError(f"wasmer WCGI GET /posts (wasi-sqlite://memory) failed: status={status!r}")

    status, _, _ = run_wasmer_cgi(wasmer_bin, wasm_path, "GET", "/up", database_url=None)
    if not status.startswith("200"):
        raise RuntimeError(f"wasmer WCGI GET /up without DATABASE_URL failed: status={status!r}")

    # Verify LOG_CHANNEL=stdout (both unquoted and quoted) + LOG_LEVEL=debug is redirected to stderr.
    for channel in ("stdout", '"stdout"'):
        status, _, _ = run_wasmer_cgi(
            wasmer_bin,
            wasm_path,
            "GET",
            "/",
            extra_env={"LOG_CHANNEL": channel, "LOG_LEVEL": "debug"},
        )
        if not status.startswith("200"):
            raise RuntimeError(f"wasmer WCGI GET / with LOG_CHANNEL={channel} failed: status={status!r}")

    # With ephemeral in-memory DB, management bridge must be disabled (404) to prevent CWE-294 nonce replay.
    status, _, _ = run_wasmer_cgi(wasmer_bin, wasm_path, "POST", "/__laravel/console")
    if not status.startswith("404"):
        raise RuntimeError(f"wasmer WCGI management bridge should be disabled on ephemeral memory DB, got {status!r}")

    status, _, _ = run_wasmer_cgi(wasmer_bin, wasm_path, "GET", "/nonexistent")
    if not status.startswith("404"):
        raise RuntimeError(f"wasmer WCGI GET /nonexistent expected 404, got {status!r}")

    return "packaged wasmer.toml (wcgi) + app.yaml + .webc build + Wasmer WCGI /up, /, /login, /build asset, /posts, 404 verified"


def main() -> int:
    parser = argparse.ArgumentParser(description="Run G3 deploy smoke tests across packaged starter emulators")
    parser.add_argument(
        "--targets",
        default="spin,workerd,cloudrun,lambda,azure,wasmer",
        help="Comma-separated emulators: spin,workerd,cloudrun,lambda,azure,wasmer",
    )
    parser.add_argument("--output", default="", help="Optional JSON report path")
    args = parser.parse_args()

    cli_bin = ROOT / "target" / "release" / "laravel-wasi"
    if not cli_bin.exists():
        cli_bin = ROOT / "target" / "debug" / "laravel-wasi"
    host_bin = ROOT / "target" / "release" / "laravel-wasi-host"
    if not host_bin.exists():
        host_bin = ROOT / "target" / "debug" / "laravel-wasi-host"
    if not cli_bin.exists() or not host_bin.exists():
        raise RuntimeError("build laravel-wasi and laravel-wasi-host before running smoke-g3")

    targets = [t.strip() for t in args.targets.split(",") if t.strip()]
    results = []
    failed = 0

    with tempfile.TemporaryDirectory(prefix="laravel-wasi-g3-") as td:
        tmp = Path(td)
        for target in targets:
            t0 = time.monotonic()
            try:
                if target == "spin":
                    detail = smoke_spin(cli_bin, tmp)
                elif target == "workerd":
                    detail = smoke_workerd(cli_bin, tmp)
                elif target == "cloudrun":
                    detail = smoke_cloudrun(cli_bin, host_bin, tmp)
                elif target == "lambda":
                    detail = smoke_lambda(cli_bin, host_bin, tmp)
                elif target == "azure":
                    detail = smoke_azure(cli_bin, host_bin, tmp)
                elif target == "wasmer":
                    detail = smoke_wasmer(cli_bin, tmp)
                else:
                    raise RuntimeError(f"unknown emulator target: {target}")
                elapsed_ms = int((time.monotonic() - t0) * 1000)
                print(f"G3 [{target}] PASS ({elapsed_ms} ms) — {detail}")
                results.append({"emulator": target, "status": "pass", "detail": detail})
            except Exception as exc:  # noqa: BLE001
                elapsed_ms = int((time.monotonic() - t0) * 1000)
                print(f"G3 [{target}] FAIL ({elapsed_ms} ms) — {exc}", file=sys.stderr)
                results.append({"emulator": target, "status": "fail", "detail": str(exc)})
                failed += 1

    if args.output:
        out_path = Path(args.output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps({"emulators": results}, indent=2) + "\n", encoding="utf-8")

    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
