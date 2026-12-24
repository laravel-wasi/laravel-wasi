# Sourced by the scripts that serve `tests/wasi-app` under a host: what the application must answer
# behind any entry. The caller sets `BASE` and `PORT`.

log="$(mktemp)"
server=""
trap 'kill "${server}" 2>/dev/null || true; rm -f "${log}"' EXIT

fail() {
    cat "${log}" >&2
    echo "FAILED under ${host}: $*" >&2
    exit 1
}

# `expect <what> <expected> curl-arguments...`: the response body must be exactly `<expected>`.
expect() {
    local what="$1" expected="$2" actual
    shift 2
    actual="$(curl -s --max-time 20 "$@")" || fail "${what}: no response"
    [[ "${actual}" == "${expected}" ]] || fail "${what}: expected \`${expected}\`, got \`${actual:0:300}\`"
    echo "ok   ${what}"
}

# `expect_match <what> <regex> curl-arguments...`
expect_match() {
    local what="$1" pattern="$2" actual
    shift 2
    actual="$(curl -s --max-time 20 "$@")" || fail "${what}: no response"
    [[ "${actual}" =~ ${pattern} ]] || fail "${what}: expected to match \`${pattern}\`, got \`${actual:0:300}\`"
    echo "ok   ${what}"
}

# `xsrf_token <cookie jar>`: the CSRF token a browser's script would read from its cookie.
xsrf_token() {
    awk '$6 == "XSRF-TOKEN" { print $7 }' "$1" | python3 -c 'import sys, urllib.parse; print(urllib.parse.unquote(sys.stdin.read().strip()))'
}

# `run_under <host> <client-ip> <detached> command...`: serves the application with the command and checks it.
# `<detached>` is non-empty where a task that a handler leaves behind keeps running after the response.
run_under() {
    host="$1"
    local client_ip="$2" detached="$3"
    shift 3
    echo "== ${host}"
    "$@" >"${log}" 2>&1 &
    server=$!

    local ready=""
    for _ in $(seq 1 120); do
        kill -0 "${server}" 2>/dev/null || fail "the host exited before serving"
        if curl -s -o /dev/null --max-time 20 "${BASE}/"; then
            ready=1
            break
        fi
        sleep 1
    done
    [[ -n "${ready}" ]] || fail "the host never answered"
    # What a script's application needs before it can answer, such as its tables.
    if declare -F host_setup >/dev/null; then
        host_setup
    fi

    expect "a route answers" "Hello from Laravel" "${BASE}/"
    expect "the application boots once in an instance" "boots=1 requests=1" "${BASE}/instance"
    expect "the request body reaches the handler" "hello body" -X POST -d "hello body" "${BASE}/echo"
    expect "a handler waits on a timer" "slept" "${BASE}/sleep"
    expect "the status of an unmatched request is 404" "404" -o /dev/null -w '%{http_code}' "${BASE}/missing"

    # The client's address, where the host reports one, and never the header it came in.
    expect "the scheme, the host and the client's address" \
        "ip=${client_ip} secure=false url=http://localhost:${PORT}/api/client forwarded=false" "${BASE}/client"
    expect_match "a client can't choose its own address" "^ip=${client_ip} " \
        -H "spin-client-addr: 203.0.113.9:1" "${BASE}/client"

    # Four chunks, each after a 200 ms timer that fires once the handler has returned.
    local stream seconds
    stream="$(curl -sN --max-time 20 -w '%{time_total}' "${BASE}/stream")" || fail "the stream: no response"
    seconds="${stream##*$'\n'}"
    [[ "${stream%$'\n'*}" == $'chunk 0\nchunk 1\nchunk 2\nchunk 3' ]] || fail "the stream: got \`${stream:0:300}\`"
    awk -v s="${seconds}" 'BEGIN { exit !(s >= 0.8 && s < 10) }' || fail "the stream took ${seconds}s, not about 0.8s"
    echo "ok   a streamed response waits on timers between chunks (${seconds}s)"

    # 70,000 bytes: more than one frame of a request body.
    local upload
    upload="$(mktemp)"
    head -c 70000 /dev/zero | tr '\0' 'u' > "${upload}"
    printf '\x89PNG\r\n\x1a\n' | dd of="${upload}" conv=notrunc status=none
    expect "an upload is read without a temporary directory" \
        "name=photo.png size=70000 type=image/png first=137 note=hello" \
        -F "note=hello" -F "file=@${upload};filename=photo.png" "${BASE}/upload"
    expect "a body over its route's limit is refused" "413" -o /dev/null -w '%{http_code}' \
        -X POST -H "Content-Type: text/plain" --data-binary "@${upload}" "${BASE}/small"
    expect "a body within the limit is read" "5" -X POST -H "Content-Type: text/plain" -d "hello" "${BASE}/small"
    # Without a declared length, the limit is held as the body is read.
    expect "a chunked body over the limit is refused as it's read" "413" -o /dev/null -w '%{http_code}' \
        -X POST -H "Content-Type: text/plain" -H "Transfer-Encoding: chunked" --data-binary "@${upload}" "${BASE}/small"
    rm -f "${upload}"

    local events
    events="$(curl -sN --max-time 20 "${BASE}/events" | tr -d '\r')" || fail "the event stream: no response"
    [[ "${events}" == "event: update"$'\n'"data: first"$'\n\n'":"*"event: done"$'\n'"data: second"$'\n\n'* ]] \
        || fail "the event stream: got \`${events:0:300}\`"
    echo "ok   server-sent events arrive in order, with a keep-alive comment while the stream is idle"

    expect "the HTTP client fails without a server, and doesn't trap" "no connection" "${BASE}/fetch"

    # The view and Vite's manifest are compiled in: no host gives the application a `resources` directory.
    local site="${BASE%/api}"
    expect_match "the welcome page renders from an embedded view" \
        '<script data-page="app" type="application/json">\{"component":"Welcome"' "${site}/"
    expect_match "its script is the file Vite's embedded manifest names" \
        '<script type="module" src="/build/assets/app-4f1c2a9b\.js"></script>' "${site}/"
    expect_match "an Inertia visit gets the page as JSON" '^\{"component":"Welcome","props":\{.*"laravelVersion":' \
        -H "X-Inertia: true" -H "X-Inertia-Version: 7f3d80646f24e6e0" "${site}/"

    # So are the translations: there is no `lang` directory either.
    expect "text and a plural are translated from embedded files" "Nástěnka: 3 komentáře" "${BASE}/translated"

    # A session kept across requests, in whichever store the host was given.
    local jar
    jar="$(mktemp)"
    expect "a session starts" "visits=1" -c "${jar}" -b "${jar}" "${site}/visits"
    expect "the session is the same on the next request" "visits=2" -c "${jar}" -b "${jar}" "${site}/visits"
    expect "a write without the CSRF token is refused" "403" -o /dev/null -w '%{http_code}' \
        -c "${jar}" -b "${jar}" -X POST "${site}/visits"
    expect "a write with the token goes through" "forgotten" -c "${jar}" -b "${jar}" \
        -H "X-XSRF-TOKEN: $(xsrf_token "${jar}")" -X POST "${site}/visits"
    expect "and the session has changed" "visits=1" -c "${jar}" -b "${jar}" "${site}/visits"
    rm -f "${jar}"

    expect "a password is hashed and checked" "right=true wrong=false" "${BASE}/hash"
    expect "a value is encrypted and read back" "sealed=true opened=for your eyes only" "${BASE}/crypt"

    if [[ -n "${detached}" ]]; then
        # The task sleeps 500 ms after its response was sent.
        expect "a handler leaves a task behind" "detached" "${BASE}/detached"
        sleep 1
        expect "the task it left behind runs to its end" "true" "${BASE}/detached/done"
    fi
    if declare -F host_checks >/dev/null; then
        host_checks
    fi

    # A panic after the response was sent, such as one in a request's log line, fails no request.
    sleep 1
    if grep -q "panicked at" "${log}"; then
        fail "the application panicked"
    fi
    echo "ok   nothing panicked"

    kill "${server}" 2>/dev/null || true
    wait "${server}" 2>/dev/null || true
}
