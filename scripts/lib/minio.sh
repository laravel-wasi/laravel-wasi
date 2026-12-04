# Sourced by the scripts whose host serves an S3 disk. `start_minio` runs a disposable MinIO in Docker
# on `MINIO_PORT`, with the bucket `MINIO_BUCKET`, and sets `MINIO_ENDPOINT` to it.

MINIO_PORT="${MINIO_PORT:-55439}"
MINIO_IMAGE="${MINIO_IMAGE:-pgsty/minio:RELEASE.2026-08-04T00-00-00Z}"
MINIO_CONTAINER="laravel-wasi-minio-${MINIO_PORT}"
MINIO_BUCKET="${MINIO_BUCKET:-laravel-wasi}"
export MINIO_ACCESS_KEY="${MINIO_ACCESS_KEY:-storage-test}"
export MINIO_SECRET_KEY="${MINIO_SECRET_KEY:-storage-test-secret}"

start_minio() {
    command -v docker >/dev/null || { echo "docker not found" >&2; exit 1; }
    docker rm -f "${MINIO_CONTAINER}" >/dev/null 2>&1 || true
    docker run -d --name "${MINIO_CONTAINER}" -p "127.0.0.1:${MINIO_PORT}:9000" \
        -e MINIO_ROOT_USER="${MINIO_ACCESS_KEY}" -e MINIO_ROOT_PASSWORD="${MINIO_SECRET_KEY}" \
        "${MINIO_IMAGE}" server /data >/dev/null
    MINIO_ENDPOINT="http://127.0.0.1:${MINIO_PORT}"
    for _ in $(seq 1 60); do
        if curl -sf "${MINIO_ENDPOINT}/minio/health/live" >/dev/null; then
            docker exec "${MINIO_CONTAINER}" sh -c \
                'mc alias set local http://127.0.0.1:9000 "${MINIO_ROOT_USER}" "${MINIO_ROOT_PASSWORD}" && mc mb "local/$0"' \
                "${MINIO_BUCKET}" >/dev/null
            return
        fi
        sleep 1
    done
    docker logs "${MINIO_CONTAINER}" >&2
    echo "MinIO never came up" >&2
    exit 1
}

stop_minio() {
    docker rm -f "${MINIO_CONTAINER}" >/dev/null 2>&1 || true
}
