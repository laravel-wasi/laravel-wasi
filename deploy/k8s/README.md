# Kubernetes Deployment (`laravel-wasi-server`)

`deploy/k8s/deployment.yaml` runs a distroless `laravel-wasi-server` pod with:

- Dedicated admin listener on `:9090` (`/healthz`, `/livez`, `/readyz`, Prometheus `/metrics`) restricted by `NetworkPolicy` to the `monitoring` namespace.
- Graceful `SIGTERM` drain (`terminationGracePeriodSeconds: 30`).
- Read-only root filesystem, non-root user, and all Linux capabilities dropped.

## High-Density Multi-Tenant Pods (Bypassing the 110-Pod Node Limit)

Kubernetes defaults to 110 pods per node. Instead of running one pod per Laravel app, pack many apps into a single `laravel-wasi-server` pod with `LARAVEL_WASI_TENANTS` (semicolon-separated `--tenant` specs):

```yaml
env:
  - name: LARAVEL_WASI_TENANTS
    value: >-
      app1.example.com=/srv/app1.cwasm,assets=/pkg=/srv/app1/pkg,max-memory-mib=64,instances=8,cert=/tls/app1/tls.crt,key=/tls/app1/tls.key;
      app2.example.com=/srv/app2.cwasm,assets=/pkg=/srv/app2/pkg,max-memory-mib=64,instances=8,cert=/tls/app2/tls.crt,key=/tls/app2/tls.key
  - name: LARAVEL_WASI_COMPRESS
    value: "true"
  - name: LARAVEL_WASI_TLS_RELOAD_SECS
    value: "30"
```

Each tenant gets an isolated Wasmtime instance pool, memory ceiling, static asset mount, and optional SNI TLS certificate.

## TLS SNI Hot Reload

`laravel-wasi-server` watches certificate files without dropping connections:

- **Periodic polling (`LARAVEL_WASI_TLS_RELOAD_SECS=30`):** Compatible with Kubernetes `Secret` / `cert-manager` atomic symlink rotations. Only reloads when PEM bytes change.
- **Immediate reload (`SIGHUP`):** Forces an immediate reload of global and per-tenant certificates.
- **Fail-safe:** If any updated cert/key pair is malformed, expired, or has a mismatched tenant SAN, the previous certificates remain active and `laravel_wasi_tls_cert_reloads_total{result="error"}` increments.

## Opt-In HTTP/3 (QUIC)

Enable HTTP/3 alongside TLS HTTP/1.1 + HTTP/2:

```yaml
env:
  - name: LARAVEL_WASI_TLS_CERT
    value: /tls/tls.crt
  - name: LARAVEL_WASI_TLS_KEY
    value: /tls/tls.key
  - name: LARAVEL_WASI_HTTP3
    value: "true"
  # Optional: advertise an external UDP port in Alt-Svc when behind a LoadBalancer/NodePort
  - name: LARAVEL_WASI_HTTP3_ALT_SVC_PORT
    value: "443"
```

Expose both `TCP` and `UDP` on the same container port in your `Deployment` and `Service` when `LARAVEL_WASI_HTTP3=true`.

## Prometheus Metrics

Admin `/metrics` exports:

- `laravel_wasi_requests_total`, `laravel_wasi_requests_in_flight`, `laravel_wasi_request_duration_seconds`
- `laravel_wasi_requests_by_protocol_total{protocol="http1|https1|h2|h3"}`
- `laravel_wasi_compressed_responses_total{encoding="br|gzip"}`
- `laravel_wasi_tls_cert_reloads_total{result="ok|error"}`
- `laravel_wasi_tls_cert_reload_timestamp_seconds`

## `FROM scratch` Wasm OCI (`containerd-shim-laravel-v1`)

For zero-rootfs Wasm pods running directly on containerd without a Linux container image, see [`deploy/k8s/shim/README.md`](shim/README.md).
