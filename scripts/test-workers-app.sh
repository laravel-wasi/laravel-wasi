#!/usr/bin/env bash
# Builds `tests/workers-app`, the application of `tests/wasi-app` behind `laravel::main!`, as a
# Cloudflare Worker, and checks what it answers in workerd (wrangler's local runtime).
# Needs `worker-build` (cargo install worker-build) and either `npx` or `bun`.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WRANGLER_VERSION="4.170.0"
PORT="${PORT:-8795}"
# The application trusts the host in `APP_URL`, which is `localhost` by default.
BASE="http://localhost:${PORT}/api"

if command -v npx >/dev/null; then
    runner=(npx --yes)
else
    runner=(bun x)
fi

cd "${ROOT_DIR}/tests/workers-app"
worker-build --release

# shellcheck source=scripts/lib/app-checks.sh
source "${ROOT_DIR}/scripts/lib/app-checks.sh"

host_checks() {
    # The console bridge is mounted on a Worker too, and a Worker has no database to record a nonce in yet.
    expect "an unsigned request to the console bridge is refused" "401" -o /dev/null -w '%{http_code}' \
        -H "Content-Type: application/json" -d '{"argv":["route:list"]}' "http://localhost:${PORT}/__laravel/console"
    expect "a handler awaits a binding, whose future isn't Send" "stored in KV" "${BASE}/binding"
    expect "the Worker's variables are the application's environment" "Laravel on Workers" "${BASE}/name"
    # Cloudflare's assets answer for a file in `public`, before the Worker is asked.
    expect_match "the script the welcome page names is served as a static asset" "Stands in for a Vite build" \
        "http://localhost:${PORT}/build/assets/app-4f1c2a9b.js"
    # workerd keeps the isolate, and with it the application, from one request to the next.
    expect "the application is booted once for every request" "boots=1 requests=2" "${BASE}/instance"

    # D6: outbound HTTP client over Cloudflare Workers `fetch` (GET, POST JSON, multipart, streaming, redirect::Policy::none).
    local mock_port=18796
    python3 -c '
import http.server, json, sys

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_GET(self):
        if self.path == "/echo":
            val = self.headers.get("x-d6-check", "")
            uval_bytes = self.headers.get("x-d6-unicode", "").encode("latin-1")
            self.send_response(200)
            self.send_header("x-d6-echo", val)
            if uval_bytes:
                self._headers_buffer.append(b"x-d6-unicode-echo: " + uval_bytes + b" \xf0\x9f\x9a\x80\r\n")
            self.end_headers()
            self.wfile.write(b"ok")
        elif self.path == "/stream":
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.end_headers()
            self.wfile.write(b"part1-")
            self.wfile.flush()
            self.wfile.write(b"part2")
        elif self.path == "/redirect":
            self.send_response(302)
            self.send_header("Location", "/echo")
            self.end_headers()
        elif self.path == "/auth":
            auth = self.headers.get("Authorization", "")
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"auth-ok" if auth == "Basic cmVwb3J0ZXI6c0BjcmV0" else auth.encode("utf-8"))
        elif self.path == "/see-target":
            ce = self.headers.get("Content-Encoding")
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"ce-cleared" if ce is None else f"ce={ce}".encode("utf-8"))
        else:
            self.send_response(404)
            self.end_headers()
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length)
        if self.path == "/json":
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(body)
        elif self.path == "/multipart":
            ok = b"name=\"field\"" in body and b"val" in body and b"filename=\"Quarter \\\"4\\\".pdf\"" in body and b"payload" in body
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"mp-ok" if ok else b"mp-bad")
        elif self.path == "/see-other":
            self.send_response(303)
            self.send_header("Location", "/see-target")
            self.end_headers()
        elif self.path == "/emails":
            import json
            auth_ok = self.headers.get("Authorization") == "Bearer re_workers_secret"
            idem_ok = bool(self.headers.get("Idempotency-Key"))
            data = json.loads(body.decode("utf-8"))
            body_ok = (
                data.get("subject") == "Workers Resend"
                and data.get("to") == ["worker@example.com"]
                and len(data.get("attachments", [])) == 1
                and data["attachments"][0].get("filename") == "hi.txt"
            )
            if auth_ok and idem_ok and body_ok:
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b"{\"id\":\"re_workers_1\"}")
            else:
                self.send_response(400)
                self.end_headers()
                self.wfile.write(b"{\"message\":\"bad resend payload\"}")
        elif self.path == "/v2/email/outbound-emails":
            import base64, hashlib, json
            auth = self.headers.get("Authorization", "")
            amz_date = self.headers.get("x-amz-date", "")
            payload_hash = self.headers.get("x-amz-content-sha256", "")
            expected_hash = hashlib.sha256(body).hexdigest()
            data = json.loads(body.decode("utf-8"))
            raw_mime = base64.b64decode(data.get("Content", {}).get("Raw", {}).get("Data", "")).decode("utf-8", "replace")
            ok = (
                auth.startswith(f"AWS4-HMAC-SHA256 Credential=AKIAWORKERS/{amz_date[:8]}/us-east-1/ses/aws4_request, SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date, Signature=")
                and payload_hash == expected_hash
                and data.get("Destination", {}).get("ToAddresses") == ["worker@example.com"]
                and "Workers SES" in raw_mime
                and "Hi from SES HTTP" in raw_mime
            )
            if ok:
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b"{\"MessageId\":\"ses_workers_1\"}")
            else:
                self.send_response(400)
                self.end_headers()
                self.wfile.write(b"{\"message\":\"bad ses sigv4 payload\"}")
        else:
            self.send_response(404)
            self.end_headers()

http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
' "${mock_port}" &
    local mock_pid=$!
    # Wait briefly for the mock HTTP server to bind.
    for _ in $(seq 1 30); do
        if curl -sf "http://127.0.0.1:${mock_port}/echo" >/dev/null 2>&1; then
            break
        fi
        sleep 0.1
    done
    expect "HTTP client sends GET/POST/multipart/stream/no-redirect/auth/unicode/303 via Workers fetch" \
        'get=200:workers:José 🚀:ok|post={"hello":"d6"}|mp=mp-ok|stream=part1-part2|redir=302|auth=auth-ok|see=ce-cleared' \
        "${BASE}/client-roundtrip"
    expect "Mail sends via Resend, SES HTTP (SigV4), log, and fake on Workers" \
        'resend=re_workers_1|ses=ses_workers_1|log=ok|fake=1' \
        "${BASE}/mail-roundtrip"
    expect "Events, workflows (laravel_rt timers), and feature flags work on Workers" \
        'event=ok|workflow=ok|feature=ok' \
        "${BASE}/d7-roundtrip"
    kill "${mock_pid}" 2>/dev/null || true
    wait "${mock_pid}" 2>/dev/null || true
}

# wrangler listens on IPv4 only, so `localhost` is never `::1`.
# workerd reports the peer's address, and the request waits for the task its handler left behind.
run_under "workerd" "127.0.0.1" detached "${runner[@]}" "wrangler@${WRANGLER_VERSION}" dev --local --ip 127.0.0.1 --port "${PORT}"
