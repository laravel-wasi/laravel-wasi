#!/usr/bin/env bash
# Builds `tests/wasi-app`, an application behind `laravel::main!`, as one wasi:http component, and
# checks what it answers under `wasmtime serve`, under Spin and under the laravel-wasi host, whose
# limits and shutdown it checks too.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
PORT="${PORT:-8793}"
# The application trusts the host in `APP_URL`, which is `localhost` by default.
BASE="http://localhost:${PORT}/api"

find_tool() {
    local name="$1" home="$2"
    if [[ -x "${home}/${name}" ]]; then
        echo "${home}/${name}"
    else
        command -v "${name}" || { echo "${name} not found; run scripts/install-${name}.sh" >&2; exit 1; }
    fi
}
wasmtime="$(find_tool wasmtime "${WASMTIME_HOME:-${ROOT_DIR}/.wasmtime}")"
spin="$(find_tool spin "${SPIN_HOME:-${ROOT_DIR}/.spin}")"

cargo build --locked --release -p laravel-wasi-host-core --manifest-path "${ROOT_DIR}/Cargo.toml"
laravel_host="$(cargo metadata --format-version 1 --no-deps --manifest-path "${ROOT_DIR}/Cargo.toml" \
    | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')/release/laravel-wasi-host"

cd "${ROOT_DIR}/tests/wasi-app"
component="target/wasm32-wasip2/release/laravel-wasi-app.wasm"

CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang" AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar" \
    RUSTFLAGS="--cfg tokio_unstable" cargo build --locked --release --target wasm32-wasip2

# shellcheck source=scripts/lib/app-checks.sh
source "${ROOT_DIR}/scripts/lib/app-checks.sh"
# shellcheck source=scripts/lib/console.sh
source "${ROOT_DIR}/scripts/lib/console.sh"
# shellcheck source=scripts/lib/postgres.sh
source "${ROOT_DIR}/scripts/lib/postgres.sh"
# shellcheck source=scripts/lib/minio.sh
source "${ROOT_DIR}/scripts/lib/minio.sh"
# `spin.toml` grants the component the one address the server is started on.
unset LARAVEL_TEST_POSTGRES_URL
start_postgres
trap 'kill "${server}" 2>/dev/null || true; rm -f "${log}"; stop_postgres' EXIT

APP_KEY="base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="

# The guest's own commands, which its host asks it to run over the signed console bridge: its tables
# are made by `migrate`, before anything else is asked of it.
host_setup() {
    local site="${BASE%/api}" output
    expect "an unsigned request to the console bridge is refused" "401" -o /dev/null -w '%{http_code}' \
        -H "Content-Type: application/json" -d '{"argv":["migrate"]}' "${site}/__laravel/console"
    output="$(console "${site}" "base64:$(printf 'B%.0s' {1..42})A=" route:list 2>&1 || true)"
    [[ "${output}" == *"answered 401"* ]] || fail "a request signed with another key: ${output}"
    echo "ok   a request signed with another key is refused"

    # Each host starts from an empty database: the one before it left its rows there.
    output="$(console "${site}" "${APP_KEY}" migrate:fresh --force 2>&1)" || fail "migrate:fresh: ${output}"
    echo "ok   migrate:fresh runs in the guest"
    output="$(console "${site}" "${APP_KEY}" migrate --force 2>&1)" || fail "migrate: ${output}"
    echo "ok   migrate finds nothing left to run"
    output="$(console "${site}" "${APP_KEY}" migrate:status 2>&1)" || fail "migrate:status: ${output}"
    [[ "${output}" == *"create_users_table"* ]] || fail "migrate:status doesn't list the migration: ${output}"
    echo "ok   migrate:status lists what ran"
    # `migrate:fresh` drops every table, the one nonces are recorded in too.
    for command in route:list migrate:fresh; do
        output="$(CONSOLE_REPLAY=1 console "${site}" "${APP_KEY}" "${command}" --force 2>&1 || true)"
        [[ "${output}" == *"answered 401"* ]] || fail "a replayed ${command}: ${output}"
        echo "ok   a replayed ${command} is refused"
    done
    output="$(console "${site}" "${APP_KEY}" route:list 2>&1)" || fail "route:list: ${output}"
    [[ "${output}" == *"/register"* && "${output}" == *"/api/db"* ]] || fail "route:list misses routes: ${output}"
    echo "ok   route:list shows the application's routes"
    console "${site}" "${APP_KEY}" no:such-command >/dev/null 2>&1 && fail "an unknown command exited with 0"
    echo "ok   an unknown command's exit code comes back"
}

# `expect_as <cookie jar> <what> <expected> curl-arguments...`: `expect`, as a JSON client that keeps its
# cookies and sends the CSRF token.
expect_as() {
    local jar="$1" what="$2" expected="$3"
    shift 3
    expect "${what}" "${expected}" -c "${jar}" -b "${jar}" -H "Accept: application/json" \
        -H "X-XSRF-TOKEN: $(xsrf_token "${jar}")" "$@"
}

# Registration, login and logout, with the users in PostgreSQL.
auth_checks() {
    local site="${BASE%/api}" jar other email
    jar="$(mktemp)"
    other="$(mktemp)"
    email="taylor-${RANDOM}@example.com"

    expect "a guest is told to log in" "401" -o /dev/null -w '%{http_code}' -H "Accept: application/json" "${site}/me"
    curl -s -o /dev/null -c "${jar}" -b "${jar}" "${site}/visits"
    expect "registering without the CSRF token is refused" "403" -o /dev/null -w '%{http_code}' \
        -c "${jar}" -b "${jar}" -H "Accept: application/json" \
        -d "name=Taylor" -d "email=${email}" -d "password=a-long-password" "${site}/register"
    expect_as "${jar}" "a user registers" "registered ${email}" \
        -d "name=Taylor" -d "email=${email}" -d "password=a-long-password" "${site}/register"
    expect_as "${jar}" "and is logged in" "Taylor <${email}>" "${site}/me"
    expect_as "${jar}" "logging out" "logged out" -X POST "${site}/logout"
    expect_as "${jar}" "ends the session" "401" -o /dev/null -w '%{http_code}' "${site}/me"

    curl -s -o /dev/null -c "${other}" -b "${other}" "${site}/visits"
    expect_as "${other}" "a wrong password is a validation error" "422" -o /dev/null -w '%{http_code}' \
        -d "email=${email}" -d "password=not-the-password" "${site}/login"
    expect_as "${other}" "the right password logs in" "logged in ${email}" \
        -d "email=${email}" -d "password=a-long-password" "${site}/login"
    expect_as "${other}" "and the user is known on the next request" "Taylor <${email}>" "${site}/me"

    # `db:seed` creates a user from the model's factory.
    local seeded="${jar}" output
    : >"${seeded}"
    output="$(console "${site}" "${APP_KEY}" db:seed --force 2>&1)" || fail "db:seed: ${output}"
    curl -s -o /dev/null -c "${seeded}" -b "${seeded}" "${site}/visits"
    expect_as "${seeded}" "the user db:seed made logs in" "logged in seeded@example.com" \
        -d "email=seeded@example.com" -d "password=password" "${site}/login"
    rm -f "${jar}" "${other}"
}

# The guest opens the connection to PostgreSQL itself, over the sockets its host grants it.
host_checks() {
    expect "a transaction on PostgreSQL, over TLS" "sum=42 encrypted=true" "${BASE}/db"
    expect "a second request in the instance finds the connection usable" "sum=42 encrypted=true" "${BASE}/db"
    # The server's certificate is self-signed.
    expect_match "a certificate nothing vouches for is refused" 'invalid peer certificate' \
        -H "Accept: application/json" "${BASE}/db/verified"
    auth_checks
}

# `wasmtime serve` reports no client address; Spin reports the peer's. A task a handler leaves behind
# only advances while a request is being served, so when it finishes isn't checked.
# A test key: the `web` group encrypts its cookies. Spin's is in `spin.toml`, with the same database.
# Sessions are rows in PostgreSQL under Wasmtime, and the cookie itself under Spin.
run_under "wasmtime serve" "0.0.0.0" "" "${wasmtime}" serve --addr "127.0.0.1:${PORT}" -Scli \
    -Sinherit-network -Sallow-ip-name-lookup \
    --env "APP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" --env "APP_DEBUG=true" \
    --env "SESSION_DRIVER=database" \
    --env "DATABASE_URL=${LARAVEL_TEST_POSTGRES_URL}?sslmode=require" "${component}"
sessions="$(docker exec "${POSTGRES_CONTAINER}" psql -tA -U postgres -d postgres -c 'SELECT COUNT(*) FROM sessions')"
[[ "${sessions}" -gt 0 ]] || { echo "FAILED: no session was stored in PostgreSQL" >&2; exit 1; }
echo "ok   ${sessions} sessions were stored in PostgreSQL"
plain="$(docker exec "${POSTGRES_CONTAINER}" psql -tA -U postgres -d postgres -c "SELECT COUNT(*) FROM users WHERE password NOT LIKE '\$2%'")"
[[ "${plain}" == "0" ]] || { echo "FAILED: a password was stored without being hashed" >&2; exit 1; }
echo "ok   every stored password is a bcrypt hash"
run_under "spin" "127.0.0.1" "" "${spin}" up --listen "127.0.0.1:${PORT}"

# The host resolves the component and guest environment from the fixture manifest. The guest names
# PostgreSQL by host name, which it resolves itself.
export APP_KEY LARAVEL_WASI_FIXTURE_DATABASE_URL="${LARAVEL_TEST_POSTGRES_URL/@127.0.0.1:/@localhost:}?sslmode=require"
# Without `--network`, the guest reaches only the manifest's `[outbound].allowed_hosts`. Two test
# servers listen on loopback, serving an empty directory: the manifest allows 55436 and not 55437.
served="$(mktemp -d)"
python3 -m http.server 55436 --bind 127.0.0.1 --directory "${served}" >/dev/null 2>&1 &
listed=$!
python3 -m http.server 55437 --bind 127.0.0.1 --directory "${served}" >/dev/null 2>&1 &
unlisted=$!
trap 'kill "${server}" "${listed}" "${unlisted}" 2>/dev/null || true; rm -rf "${log}" "${served}"; stop_postgres; stop_minio' EXIT
host_arguments=(--manifest "${ROOT_DIR}/tests/wasi-app/laravel.toml" --listen "127.0.0.1:${PORT}")
run_under "the laravel-wasi host" "127.0.0.1" "" "${laravel_host}" "${host_arguments[@]}"

# `console` without `--url` runs the command in a host of its own, with the manifest's guest
# environment and key.
in_process=(console --manifest "${ROOT_DIR}/tests/wasi-app/laravel.toml" --)
output="$("${laravel_host}" "${in_process[@]}" migrate:status 2>&1)" || fail "console migrate:status: ${output}"
[[ "${output}" == *"create_users_table"* ]] || fail "console migrate:status doesn't list the migration: ${output}"
echo "ok   laravel-wasi-host console runs a command in its own host"
output="$("${laravel_host}" "${in_process[@]}" route:list 2>&1)" || fail "console route:list: ${output}"
[[ "${output}" == *"/register"* ]] || fail "console route:list misses routes: ${output}"
echo "ok   and prints what the command printed"
"${laravel_host}" "${in_process[@]}" no:such-command >/dev/null 2>&1 && fail "console: an unknown command exited with 0"
echo "ok   and exits with the command's exit code"

# Its limits: an instance lives for three requests, a request for three seconds, in 256 MiB.
host="the laravel-wasi host, with limits"
echo "== ${host}"
"${laravel_host}" "${host_arguments[@]}" --requests-per-instance 3 --request-timeout 3 >"${log}" 2>&1 &
server=$!
for _ in $(seq 1 120); do
    kill -0 "${server}" 2>/dev/null || fail "the host exited before serving"
    curl -s -o /dev/null --max-time 20 "${BASE}/" && break
    sleep 1
done
# The request that found the host ready was the instance's first.
expect "an instance answers a second request" "boots=1 requests=1" "${BASE}/instance"
expect "and a third, with the state the second left" "boots=1 requests=2" "${BASE}/instance"
expect "then a new instance takes over" "boots=1 requests=1" "${BASE}/instance"

expect "the guest reaches a host in [outbound].allowed_hosts" "status=200 OK" "${BASE}/reach/listed"
expect "but not another port of the same address" "no connection" "${BASE}/reach/unlisted"
expect "a name in the list resolves, and its port is reachable" "connected" "${BASE}/reach/name-listed"
expect "but not another port of that name" "no connection" "${BASE}/reach/name-unlisted-port"
expect "and a name not in the list doesn't resolve" "unresolved" "${BASE}/reach/name-unlisted"
expect "the HTTP client reaches a listed name" "status=200 OK" "${BASE}/reach/http-name-listed"
expect "but not another port of it" "no connection" "${BASE}/reach/http-name-unlisted-port"

head -c 100000 /dev/zero | expect "the host rejects a body over the manifest limit" "413" \
    -o /dev/null -w '%{http_code}' --data-binary @- "${BASE}/echo"
head -c 100000 /dev/zero | expect "the host also limits chunked bodies" "413" \
    -o /dev/null -w '%{http_code}' -H "Transfer-Encoding: chunked" --data-binary @- "${BASE}/echo"
# `status_within <what> <status> <seconds> <path>`: the limit is what ends the request, and soon after it.
status_within() {
    local what="$1" status="$2" limit="$3" path="$4" answer
    answer="$(curl -s -o /dev/null --max-time 20 -w '%{http_code} %{time_total}' "${BASE}${path}")" \
        || fail "${what}: no response"
    [[ "${answer%% *}" == "${status}" ]] || fail "${what}: expected ${status}, got ${answer%% *}"
    awk -v s="${answer##* }" -v limit="${limit}" 'BEGIN { exit !(s < limit) }' \
        || fail "${what}: took ${answer##* }s"
    echo "ok   ${what} (${answer})"
}
status_within "a handler that never stops computing is stopped: 504" 504 6 /burn
expect "and the next request is answered" "Hello from Laravel" "${BASE}/"
status_within "a handler that never stops waiting is stopped: 504" 504 6 /wait
expect "and the next request is answered" "Hello from Laravel" "${BASE}/"
status_within "a handler that takes more memory than its limit fails: 500" 500 6 /grow
expect "and the next request is answered" "Hello from Laravel" "${BASE}/"

# A response still streaming at the limit is cut off: the limit covers the body.
streamed="$(curl -s -N --max-time 20 -o /dev/null -w '%{time_total}' "${BASE}/drip" || true)"
awk -v s="${streamed}" 'BEGIN { exit !(s > 2.5 && s < 6) }' || fail "a stream past the limit ran for ${streamed}s"
echo "ok   a stream past the limit is cut off (${streamed}s)"
expect "and the next request is answered" "Hello from Laravel" "${BASE}/"

# The limit runs from admission: two seconds of upload leave the stream about one more.
streamed="$( (sleep 2; printf x) | curl -s -N --max-time 20 -o /dev/null -w '%{time_total}' \
    -X GET -T - "${BASE}/drip" || true)"
awk -v s="${streamed}" 'BEGIN { exit !(s > 2.5 && s < 4.5) }' \
    || fail "a stream after a slow upload ran for ${streamed}s"
echo "ok   a slow upload counts against the stream's limit (${streamed}s)"
expect "and the next request is answered" "Hello from Laravel" "${BASE}/"

# A request in flight when the host is told to stop is answered, and the host exits cleanly.
slow="$(mktemp)"
curl -s --max-time 20 "${BASE}/slow" >"${slow}" &
client=$!
sleep 0.5
kill -TERM "${server}"
wait "${client}" || fail "the request in flight at shutdown got no response"
[[ "$(cat "${slow}")" == "slow" ]] || fail "the request in flight at shutdown: got \`$(cat "${slow}")\`"
rm -f "${slow}"
wait "${server}" || fail "the host exited with $? after a graceful shutdown"
curl -s -o /dev/null --max-time 5 "${BASE}/" && fail "the host still answers after shutdown"
echo "ok   a request in flight at shutdown is answered, and the host exits with 0"

# The build that imports `laravel-wasi:blob`, whose `laravel::storage` disks the host serves: the
# manifest's directory disk, then the same disk name on an S3 bucket.
CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang" AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar" \
    RUSTFLAGS="--cfg tokio_unstable" cargo build --locked --release --target wasm32-wasip2 \
    --features host-blob --target-dir target/host-blob
disk_component="${PWD}/target/host-blob/wasm32-wasip2/release/laravel-wasi-app.wasm"
start_minio
# Each disk gets a manifest of its own in a temporary directory, so the checks never touch the
# fixture's own `.laravel/storage`. A manifest's relative disk roots resolve against its directory.
local_manifest="$(mktemp -d)"
s3_manifest="$(mktemp -d)"
trap 'kill "${server}" "${listed}" "${unlisted}" 2>/dev/null || true; rm -rf "${log}" "${served}" "${local_manifest}" "${s3_manifest}"; stop_postgres; stop_minio' EXIT
cp laravel.toml "${local_manifest}/laravel.toml"
sed -e '/^\[storage.disks.uploads\]/,/^$/d' -e '/^# The same directory/,/^$/d' laravel.toml \
    >"${s3_manifest}/laravel.toml"
for disk in uploads mirror; do
    cat >>"${s3_manifest}/laravel.toml" <<TOML

[storage.disks.${disk}]
driver = "s3"
bucket = "${MINIO_BUCKET}"
endpoint = "${MINIO_ENDPOINT}"
path_style = true
access_key_env = "MINIO_ACCESS_KEY"
secret_key_env = "MINIO_SECRET_KEY"
# MinIO ignores If-Match on deletes, so a move's source is deleted after a HEAD.
conditional_delete = "best-effort"
TOML
done
files="${local_manifest}/.laravel/storage/uploads"

storage_checks() {
    host="the laravel-wasi host, with $1"
    echo "== ${host}"
    "${laravel_host}" "${disk_component}" --manifest "$2" --listen "127.0.0.1:${PORT}" >"${log}" 2>&1 &
    server=$!
    for _ in $(seq 1 120); do
        kill -0 "${server}" 2>/dev/null || fail "the host exited before serving"
        curl -s -o /dev/null --max-time 20 "${BASE}/" && break
        sleep 1
    done
    expect "a file is stored" "stored notes/a.txt" -X PUT --data-binary "hello disk" "${BASE}/files/notes/a.txt"
    if [[ -n "${3:-}" ]]; then
        [[ "$(cat "$3/notes/a.txt" 2>/dev/null)" == "hello disk" ]] || fail "the file is not a plain file on disk"
        echo "ok   as a plain file in the disk's directory"
    fi
    expect "and read back, with the type its name implies" "hello disk (text/plain)" "${BASE}/files/notes/a.txt"
    expect "a missing file is missing" "missing" "${BASE}/files/notes/b.txt"
    expect "a read past its limit is refused" "too large" "${BASE}/too-large"
    expect "a file is copied, and the copy moved" "original=true copy=false moved=true" -X POST "${BASE}/shuffle"
    expect "a move onto the same file, through another handle or disk, fails and keeps it" \
        "refused=true refused=true kept=q1" -X POST "${BASE}/alias-move"
    expect "the disk lists its files and directories" \
        "files=archive/b.txt,notes/a.txt directories=archive,notes" "${BASE}/listing"
    expect "a file is deleted" "deleted notes/a.txt" -X DELETE "${BASE}/files/notes/a.txt"
    expect "a directory is deleted" "deleted archive/" -X DELETE "${BASE}/directories/archive"
    expect "and the disk is empty" "files= directories=" "${BASE}/listing"
    expect "a path out of the disk is refused" "refused" "${BASE}/escape"
    expect "a disk the manifest doesn't name doesn't open" "no such disk" "${BASE}/unbound-disk"
    kill "${server}" && wait "${server}" 2>/dev/null || true
}

storage_checks "a directory disk" "${local_manifest}/laravel.toml" "${files}"
# The directory disk keeps plain files; the last check above emptied it.
[[ -d "${files}" && -z "$(find "${files}" -type f -not -path '*/.laravel-wasi/*')" ]] \
    || fail "the directory disk was not emptied: $(find "${files}" -type f)"
storage_checks "an S3 disk" "${s3_manifest}/laravel.toml"

# Background triggers (E4): the host polls `/__laravel/queue/work` and ticks
# `/__laravel/schedule/run` automatically with no external worker or cron.
echo "== the laravel-wasi host, with queue & schedule triggers"
trigger_manifest="$(mktemp -d)"
trap 'kill "${server}" "${listed}" "${unlisted}" 2>/dev/null || true; rm -rf "${log}" "${served}" "${local_manifest}" "${s3_manifest}" "${trigger_manifest}"; stop_postgres; stop_minio' EXIT
cp laravel.toml "${trigger_manifest}/laravel.toml"
cat >>"${trigger_manifest}/laravel.toml" <<'TOML'

[queue]
driver = "database"
poll_interval_ms = 200
max_jobs = 5
max_time_ms = 5000

[schedule]
enabled = true
tick_interval_secs = 1
TOML
"${laravel_host}" "${component}" --manifest "${trigger_manifest}/laravel.toml" \
    --env QUEUE_CONNECTION=database --listen "127.0.0.1:${PORT}" >"${log}" 2>&1 &
server=$!
for _ in $(seq 1 120); do
    kill -0 "${server}" 2>/dev/null || fail "the host exited before serving triggers"
    curl -s -o /dev/null --max-time 20 "${BASE}/" && break
    sleep 1
done
expect "a job is dispatched for the host queue trigger" "dispatched" -X POST "${BASE}/triggers/setup"
trigger_events=""
for _ in $(seq 1 30); do
    trigger_events="$(curl -sf --max-time 5 "${BASE}/triggers/status" || true)"
    [[ "${trigger_events}" == "queue:auto,schedule" ]] && break
    sleep 0.5
done
[[ "${trigger_events}" == "queue:auto,schedule" ]] \
    || fail "host triggers did not run both queue and schedule: got \`${trigger_events}\`"
echo "ok   host queue polling and schedule triggers ran automatically (${trigger_events})"
kill -TERM "${server}"
wait "${server}" || fail "the host with triggers exited with $? after shutdown"
echo "ok   host with triggers shut down cleanly"
