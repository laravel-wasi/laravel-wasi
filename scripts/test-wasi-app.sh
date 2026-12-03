#!/usr/bin/env bash
# Builds `tests/wasi-app`, an application behind `laravel::main!`, as one wasi:http component, and
# checks what it answers under `wasmtime serve` and under Spin.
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
    output="$(console "${site}" "base64:$(printf 'B%.0s' {1..43})=" route:list 2>&1 || true)"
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
    expect "registering without the CSRF token is refused" "419" -o /dev/null -w '%{http_code}' \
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
