# Kubernetes `containerd-shim-laravel-v1` + `FROM scratch` Wasm OCI

Run `laravel-wasi` apps as tiny `FROM scratch` Wasm OCI images (no Linux OS, no libc, no host binary inside the container image) using `containerd-shim-laravel-v1` (`io.containerd.laravel.v1`).

## 1. Build the Shim Binary

On Linux (`protobuf-compiler` and `libseccomp-dev` required):

```bash
cd host/shim
cargo build --release --bin containerd-shim-laravel-v1
# Binary: host/shim/target/release/containerd-shim-laravel-v1
```

## 2. Build a `FROM scratch` Wasm OCI Image

Stage your Mailbox v2 core Wasm module and optional static assets:

```bash
mkdir -p /tmp/laravel-wasm-ctx/app/public
cp target/wasm32-wasip2/release/laravel_wasi_bench_compare_mailbox.wasm /tmp/laravel-wasm-ctx/app/core.wasm
cp -r benchmarks/compare/public/pkg /tmp/laravel-wasm-ctx/app/public/pkg

docker build -f deploy/k8s/shim/Dockerfile.wasm \
  -t ghcr.io/example/laravel-wasi-app:wasm \
  /tmp/laravel-wasm-ctx
```

### Node-side AOT Precompilation Cache (`application/wasm` OCI layer)

`docker build` emits a standard filesystem layer (so `LaravelSandbox` compiles `/core.wasm` on pod start and rejects untrusted `.cwasm` files in the image rootfs).

To enable containerd's node-side AOT content-store cache (`LaravelCompiler`), push the `.wasm` module as a single-manifest OCI image with an `application/wasm` layer (for example via `oras` or `buildx --output type=image,annotation.module.wasm.image/variant=compat-smart`; note that `containerd-shim-wasm 1.0.1` requires a direct OCI manifest rather than a multi-arch OCI index when no filesystem copy of the module is present). Containerd compiles the layer once per node and caches the native `.cwasm` under `runwasi.io/precompiled/laravel/<cache_key>`.

## 3. Install the Shim & Deploy on Kubernetes

```bash
# Label target nodes
kubectl label node <node-name> laravel-wasi.dev/shim=true

# Install containerd-shim-laravel-v1 on labeled nodes and register io.containerd.laravel.v1
kubectl apply -f deploy/k8s/shim/installer-daemonset.yaml

# Register RuntimeClass `laravel`
kubectl apply -f deploy/k8s/shim/runtimeclass.yaml

# Create APP_KEY secret and deploy the Wasm workload
kubectl create secret generic laravel-wasi-secrets \
  --from-literal=APP_KEY="base64:$(openssl rand -base64 32)"
kubectl apply -f deploy/k8s/shim/deployment-shim.yaml
```

## Environment Variables

- `LARAVEL_WASI_ADDR` (default `0.0.0.0:8080`): HTTP listen address.
- `LARAVEL_WASI_ADMIN_ADDR` (optional, e.g. `0.0.0.0:9090`): `/healthz`, `/livez`, `/readyz`, `/metrics`.
- `LARAVEL_WASI_THREADS` (default `auto`): cgroup v2/v1 quota-aware worker thread count.
- `LARAVEL_WASI_ASSETS` (optional, e.g. `/pkg=/public/pkg`): comma-separated `/prefix=/path` RAM-backed static mounts.
- `LARAVEL_WASI_TLS_CERT` / `LARAVEL_WASI_TLS_KEY` (optional): direct TLS 1.2/1.3 + HTTP/2.
- All non-`LARAVEL_WASI_*` container env vars (`APP_KEY`, `APP_URL`, `APP_ENV`, `DATABASE_URL`, etc.) are automatically forwarded into the Laravel Wasm guest.
