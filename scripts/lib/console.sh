# shellcheck shell=bash
# Runs a command of a served application over the console bridge, `POST /__laravel/console`, signing
# the request as `docs/contracts.md` section 3 specifies.
#
# `console <site> <app key> argument...` prints the command's output, and returns its exit code. It
# signs with `laravel-wasi-host console` when `laravel_host` names that binary. With `CONSOLE_REPLAY`
# set, it signs here, sends the request a second time and reports what the bridge answered.
console() {
    local site="$1" key="$2"
    shift 2
    if [[ -n "${laravel_host:-}" && -z "${CONSOLE_REPLAY:-}" ]]; then
        # The key goes in the environment, not the arguments, which other users of this machine can read.
        APP_KEY="${key}" "${laravel_host}" console --url "${site}" --env APP_KEY -- "$@"
        return
    fi
    python3 - "${site}" "${key}" "$@" <<'PYTHON'
import base64, hashlib, hmac, json, os, secrets, sys, time, urllib.error, urllib.request

site, app_key, argv = sys.argv[1], sys.argv[2], sys.argv[3:]
raw = base64.b64decode(app_key.removeprefix("base64:")) if app_key.startswith("base64:") else app_key.encode()
key = hmac.new(raw, b"laravel-wasi:internal-route:v1", hashlib.sha256).digest()
body = json.dumps({"argv": argv}).encode()
timestamp, nonce = str(int(time.time())), secrets.token_hex(16)
canonical = "\n".join(["POST", "/__laravel/console", timestamp, nonce, hashlib.sha256(body).hexdigest()])
request = urllib.request.Request(
    site + "/__laravel/console",
    data=body,
    headers={
        "Content-Type": "application/json",
        "X-Laravel-Wasi-Timestamp": timestamp,
        "X-Laravel-Wasi-Nonce": nonce,
        "X-Laravel-Wasi-Signature": "v1=" + hmac.new(key, canonical.encode(), hashlib.sha256).hexdigest(),
    },
)
try:
    frames = urllib.request.urlopen(request).read().decode().splitlines()
    if os.environ.get("CONSOLE_REPLAY"):
        # The same signed request a second time, which the bridge refuses.
        urllib.request.urlopen(request)
        sys.exit("the console bridge ran a replayed request")
except urllib.error.HTTPError as error:
    sys.exit(f"the console bridge answered {error.code}: {error.read().decode()}")
code = 1
for frame in map(json.loads, frames):
    if "exit_code" in frame:
        code = frame["exit_code"]
    else:
        (sys.stdout if frame["stream"] == "stdout" else sys.stderr).write(frame["data"])
sys.exit(code)
PYTHON
}
