# Releasing `laravel-wasi`

## Release Artifacts

Each tagged release (`vX.Y.Z`) builds and publishes prebuilt archives with `SHA256SUMS.txt` for:

| Target | Archives |
|---|---|
| `x86_64-unknown-linux-gnu` | `laravel-wasi-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz`, `containerd-shim-laravel-v1-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz` |
| `aarch64-unknown-linux-gnu` | `laravel-wasi-vX.Y.Z-aarch64-unknown-linux-gnu.tar.gz`, `containerd-shim-laravel-v1-vX.Y.Z-aarch64-unknown-linux-gnu.tar.gz` |
| `aarch64-apple-darwin` | `laravel-wasi-vX.Y.Z-aarch64-apple-darwin.tar.gz` |

Each `laravel-wasi-vX.Y.Z-<target>.tar.gz` archive contains:
- `laravel-wasi` (CLI)
- `laravel-wasi-host` (Wasmtime 51 WASI HTTP `0.2`/`0.3` host + `console` bridge)
- `laravel-wasi-server` (Mailbox v2 `SO_REUSEPORT` + AOT + TLS/H2/H3 server)
- `README.md`, `LICENSE.md`, and `CHANGELOG.md`

Linux targets also publish `containerd-shim-laravel-v1-vX.Y.Z-<target>.tar.gz` containing `containerd-shim-laravel-v1`.

## Local Dry-Run Packaging

```sh
./scripts/package-release.sh --version 0.1.0 --target x86_64-unknown-linux-gnu
```

Archives and `SHA256SUMS-<target>.txt` are written to `dist/release/<version>/`.

## Cutting a Release

1. Verify `version = "X.Y.Z"` matches across `Cargo.toml` (`[workspace.package]`) and `host/shim/Cargo.toml`.
2. Add a `## [X.Y.Z] - YYYY-MM-DD` section to `CHANGELOG.md`.
3. Ensure `main` is green in CI and `framework` points to a commit on `laravel-wasi/rust-framework`'s `wasi` branch.
4. Optionally rehearse via GitHub Actions **Release → Run workflow** with `dry_run: true`.
5. Push an annotated tag:

```sh
git tag -a v0.1.0 -m "Release v0.1.0"
git push origin v0.1.0
```

`.github/workflows/release.yml` validates the tag, builds all targets in parallel, verifies `SHA256SUMS.txt`, extracts release notes from `CHANGELOG.md`, and publishes the GitHub Release.
