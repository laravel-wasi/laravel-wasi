#!/usr/bin/env bash
# Runs the platform adapter contract suite, built for Spin, under the laravel-wasi host: the same
# component, against the host's SQLite, key-value and variables providers. Built again with
# `host-blob`, it also runs the blob case against a directory disk and an S3 disk in MinIO.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WASI_SDK_PATH="${WASI_SDK_PATH:-${ROOT_DIR}/.wasi-sdk}"
PORT="${PORT:-8794}"
# shellcheck source=lib/minio.sh
source "${ROOT_DIR}/scripts/lib/minio.sh"

cargo build --locked --release -p laravel-wasi-host-core --manifest-path "${ROOT_DIR}/Cargo.toml"
host="$(cargo metadata --format-version 1 --no-deps --manifest-path "${ROOT_DIR}/Cargo.toml" \
    | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')/release/laravel-wasi-host"

work="$(mktemp -d)"
server=""
cleanup() {
    [[ -n "${server}" ]] && kill "${server}" 2>/dev/null
    stop_minio
    rm -rf "${work}"
}
trap cleanup EXIT

cd "${ROOT_DIR}/crates/platform/tests/spin"
build() {
    CC_wasm32_wasip2="${WASI_SDK_PATH}/bin/clang" AR_wasm32_wasip2="${WASI_SDK_PATH}/bin/llvm-ar" \
        RUSTFLAGS="--cfg tokio_unstable" cargo build --locked --release --target wasm32-wasip2 "$@"
}
build
cp target/wasm32-wasip2/release/laravel-wasi-platform-spin.wasm "${work}/spin.wasm"
build --features host-blob
cp target/wasm32-wasip2/release/laravel-wasi-platform-spin.wasm "${work}/host-blob.wasm"

# `suite <directory> <component> [manifest lines]`: serves the component from a manifest in the
# directory, and runs the suite twice: the second run finds what the first left.
suite() {
    local dir="$1" component="$2" extra="${3:-}" log="$1/host.log" report="$1/report.txt" status="000"
    mkdir -p "${dir}"
    cat >"${dir}/laravel.toml" <<TOML
[app]
name = "laravel-wasi-platform-host"
component = "${component}"

[database.default]
driver = "sqlite"

[kv.default]

[variables]
APP_NAME = "laravel-wasi"
${extra}
TOML

    "${host}" --manifest "${dir}/laravel.toml" --listen "127.0.0.1:${PORT}" >"${log}" 2>&1 &
    server=$!
    for _ in $(seq 1 60); do
        if ! kill -0 "${server}" 2>/dev/null; then
            cat "${log}" >&2
            echo "the host exited before serving" >&2
            exit 1
        fi
        if status="$(curl -s -o "${report}" -w '%{http_code}' "http://127.0.0.1:${PORT}/")" \
            && [[ "${status}" != "000" ]]; then
            break
        fi
        sleep 1
    done

    cat "${report}"
    if [[ "${status}" != "200" ]]; then
        cat "${log}" >&2
        echo "the contract suite failed under the laravel-wasi host (HTTP ${status})" >&2
        exit 1
    fi
    status="$(curl -s -o "${report}" -w '%{http_code}' "http://127.0.0.1:${PORT}/")"
    [[ "${status}" == "200" ]] || { cat "${report}"; echo "the second run failed (HTTP ${status})" >&2; exit 1; }
    echo "ok   the suite passes again on the same files"
    kill "${server}"
    wait "${server}" 2>/dev/null || true
    server=""
}

echo "== without disks"
suite "${work}/plain" "${work}/spin.wasm"
ls "${work}/plain/.laravel/database/default.sqlite" "${work}/plain/.laravel/kv/default.sqlite" >/dev/null

echo "== a directory disk"
suite "${work}/directory" "${work}/host-blob.wasm" '
[storage.disks.default]
driver = "local"'
[[ "$(cat "${work}/directory/.laravel/storage/default/contract/b.txt")" == "b" ]]
echo "ok   objects are plain files in the disk's directory"

echo "== an S3 disk"
start_minio
# Credentials that may only touch `uploads/`, as an application's often are.
docker exec "${MINIO_CONTAINER}" sh -c '
    printf "%s" "{\"Version\":\"2012-10-17\",\"Statement\":[
        {\"Effect\":\"Allow\",\"Action\":[\"s3:GetObject\",\"s3:PutObject\",\"s3:DeleteObject\"],
         \"Resource\":[\"arn:aws:s3:::$0/uploads/*\"]},
        {\"Effect\":\"Allow\",\"Action\":[\"s3:ListBucket\"],\"Resource\":[\"arn:aws:s3:::$0\"]}]}" \
        >/tmp/uploads.json &&
    mc admin user add local uploads uploads-secret &&
    mc admin policy create local uploads /tmp/uploads.json &&
    mc admin policy attach local uploads --user uploads' "${MINIO_BUCKET}" >/dev/null
# The S3 provider's own tests, which need a bucket: conditional deletes and folder markers.
LARAVEL_WASI_TEST_S3_ENDPOINT="${MINIO_ENDPOINT}" MINIO_BUCKET="${MINIO_BUCKET}" \
    LARAVEL_WASI_TEST_S3_UPLOADS_KEY=uploads LARAVEL_WASI_TEST_S3_UPLOADS_SECRET=uploads-secret \
    cargo test --locked -q -p laravel-wasi-host-providers --manifest-path "${ROOT_DIR}/Cargo.toml" s3_
suite "${work}/s3" "${work}/host-blob.wasm" "
[storage.disks.default]
driver = \"s3\"
bucket = \"${MINIO_BUCKET}\"
endpoint = \"${MINIO_ENDPOINT}\"
path_style = true
access_key_env = \"MINIO_ACCESS_KEY\"
secret_key_env = \"MINIO_SECRET_KEY\""
