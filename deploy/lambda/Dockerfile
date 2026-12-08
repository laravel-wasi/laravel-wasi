# Multi-stage AWS Lambda container image for laravel-wasi-server + AOT .cwasm
# using AWS Lambda Web Adapter (near-zero cold start, zero Lambda-specific app code).
#
# Build (from repo root, after compiling your Mailbox v2 guest .wasm):
#   docker build -f deploy/lambda/Dockerfile \
#     --build-arg GUEST_WASM=benchmarks/compare/mailbox/target/wasm32-wasip2/release/laravel_wasi_bench_compare_mailbox.wasm \
#     --build-arg ASSETS_DIR=benchmarks/compare/public/pkg \
#     -t laravel-wasi-lambda:latest .

ARG RUST_VERSION=1.88
ARG GUEST_WASM=benchmarks/compare/mailbox/target/wasm32-wasip2/release/laravel_wasi_bench_compare_mailbox.wasm
ARG ASSETS_DIR=benchmarks/compare/public/pkg
ARG AOT_TARGET=

FROM rust:${RUST_VERSION}-bookworm AS builder
ARG GUEST_WASM
ARG ASSETS_DIR
ARG AOT_TARGET
WORKDIR /src

COPY . .
COPY ${GUEST_WASM} /tmp/app.wasm
COPY ${ASSETS_DIR} /tmp/public

RUN cargo build --release -p laravel-wasi-server \
 && if [ -n "${AOT_TARGET}" ]; then \
      /src/target/release/laravel-wasi-server --precompile /tmp/app.cwasm --target "${AOT_TARGET}" /tmp/app.wasm; \
    else \
      /src/target/release/laravel-wasi-server --precompile /tmp/app.cwasm /tmp/app.wasm; \
    fi

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=public.ecr.aws/awsguru/aws-lambda-adapter:0.9.1 /lambda-adapter /opt/extensions/lambda-adapter
COPY --from=builder /src/target/release/laravel-wasi-server /usr/local/bin/laravel-wasi-server
COPY --from=builder /tmp/app.cwasm /app/app.cwasm
COPY --from=builder /tmp/public /app/public

ENV PORT=8080 \
    AWS_LWA_PORT=8080 \
    AWS_LWA_READINESS_CHECK_PORT=9090 \
    AWS_LWA_READINESS_CHECK_PATH=/readyz \
    LARAVEL_WASI_ADDR=0.0.0.0:8080 \
    LARAVEL_WASI_ADMIN_ADDR=127.0.0.1:9090 \
    LARAVEL_WASI_THREADS=auto \
    LARAVEL_WASI_LOG_FORMAT=json

EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/laravel-wasi-server", "--assets", "/pkg=/app/public", "/app/app.cwasm"]
