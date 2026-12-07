# Multi-stage distroless image for running a precompiled (.cwasm) laravel-wasi app on Kubernetes.
#
# Build from the repository root after compiling your Wasm guest (e.g. app.wasm) and static assets:
#   docker build -f deploy/k8s/Dockerfile \
#     --build-arg WASM_MODULE=path/to/app.wasm \
#     --build-arg ASSETS_DIR=path/to/public \
#     -t ghcr.io/your-org/laravel-wasi-app:latest .

FROM rust:1.88-bookworm AS builder
WORKDIR /src
COPY . .
RUN cargo build --release -p laravel-wasi-server

ARG WASM_MODULE
ARG ASSETS_DIR=public
COPY ${WASM_MODULE} /tmp/app.wasm
COPY ${ASSETS_DIR} /tmp/public
RUN /src/target/release/laravel-wasi-server \
      --precompile /tmp/app.cwasm \
      /tmp/app.wasm

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=builder /src/target/release/laravel-wasi-server /usr/local/bin/laravel-wasi-server
COPY --from=builder /tmp/app.cwasm /app/app.cwasm
COPY --from=builder /tmp/public /app/public

EXPOSE 8080 9090
ENTRYPOINT ["/usr/local/bin/laravel-wasi-server"]
CMD [ \
  "--listen", "0.0.0.0:8080", \
  "--admin-addr", "0.0.0.0:9090", \
  "--threads", "auto", \
  "--log-format", "json", \
  "--shutdown-timeout-ms", "15000", \
  "--assets-dir", "/app/public", \
  "/app/app.cwasm" \
]
