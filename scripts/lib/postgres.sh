# Sourced by the scripts whose guests connect to PostgreSQL. `start_postgres` runs a disposable server
# in Docker on `POSTGRES_PORT`, with pgvector and a self-signed certificate, and sets
# `LARAVEL_TEST_POSTGRES_URL` to it. With that variable already set, the server it names is used.
#
# The port and the password are also in `tests/wasi-app/spin.toml`, which grants the component that
# one address.

POSTGRES_PORT="${POSTGRES_PORT:-55435}"
POSTGRES_IMAGE="${POSTGRES_IMAGE:-pgvector/pgvector:pg16}"
POSTGRES_CONTAINER="laravel-wasi-postgres-${POSTGRES_PORT}"

start_postgres() {
    if [[ -n "${LARAVEL_TEST_POSTGRES_URL:-}" ]]; then
        return
    fi
    command -v docker >/dev/null || { echo "docker not found; set LARAVEL_TEST_POSTGRES_URL instead" >&2; exit 1; }

    docker rm -f "${POSTGRES_CONTAINER}" >/dev/null 2>&1 || true
    # The key has to belong to the server's user, which a mounted file doesn't: the certificate is
    # made inside the container.
    docker run -d --name "${POSTGRES_CONTAINER}" -p "127.0.0.1:${POSTGRES_PORT}:5432" \
        -e POSTGRES_PASSWORD=secret --entrypoint sh "${POSTGRES_IMAGE}" -c '
            set -e
            openssl req -new -x509 -days 2 -nodes -subj "/CN=localhost" \
                -keyout /var/lib/postgresql/server.key -out /var/lib/postgresql/server.crt 2>/dev/null
            chown postgres:postgres /var/lib/postgresql/server.key /var/lib/postgresql/server.crt
            chmod 600 /var/lib/postgresql/server.key
            exec docker-entrypoint.sh postgres -c ssl=on -c max_connections=200 \
                -c ssl_cert_file=/var/lib/postgresql/server.crt -c ssl_key_file=/var/lib/postgresql/server.key
        ' >/dev/null

    # The image starts a temporary server to initialize the database, on a socket only: the port
    # answers once the real one is up.
    for _ in $(seq 1 60); do
        if docker exec "${POSTGRES_CONTAINER}" pg_isready -q -h 127.0.0.1 -U postgres 2>/dev/null; then
            export LARAVEL_TEST_POSTGRES_URL="postgres://postgres:secret@127.0.0.1:${POSTGRES_PORT}/postgres"
            return
        fi
        sleep 1
    done
    docker logs "${POSTGRES_CONTAINER}" >&2
    echo "PostgreSQL never came up" >&2
    exit 1
}

# `postgres_sql <statements>`: runs them on the server `start_postgres` started.
postgres_sql() {
    docker exec -i "${POSTGRES_CONTAINER}" psql -q -v ON_ERROR_STOP=1 -U postgres -d postgres -c "$1" >/dev/null
}

stop_postgres() {
    docker rm -f "${POSTGRES_CONTAINER}" >/dev/null 2>&1 || true
}
