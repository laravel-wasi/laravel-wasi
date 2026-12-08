//! `containerd-shim-wasm` (`runwasi`) shim for `laravel-wasi` apps.
//!
//! Runs `FROM scratch` Wasm OCI images (containing only `core.wasm` and
//! optional static assets) directly on [`laravel_wasi_server`], with node-side
//! AOT precompilation cached in containerd's content store for `application/wasm`
//! OCI layers.

use std::fs::File;
use std::hash::Hash;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use containerd_shim_wasm::sandbox::Sandbox;
use containerd_shim_wasm::sandbox::context::{RuntimeContext, Source, WasmLayer};
use containerd_shim_wasm::shim::{Compiler, Shim, Version, version};
use laravel_wasi_server::{EpochMode, ModuleSource, ServerConfig};

const WASM_MAGIC: [u8; 4] = *b"\0asm";
#[cfg(test)]
const ELF_MAGIC: [u8; 4] = *b"\x7fELF";

/// `containerd-shim-wasm` entrypoint for `io.containerd.laravel.v1`.
#[derive(Debug, Default)]
pub struct LaravelShim;

/// Per-container sandbox executing a `laravel-wasi` Mailbox v2 module on
/// [`laravel_wasi_server`].
#[derive(Debug, Default)]
pub struct LaravelSandbox;

/// Node-side AOT compiler caching precompiled `.cwasm` layers inside
/// containerd's content store (`runwasi.io/precompiled/laravel/<cache_key>`).
#[derive(Debug, Default)]
pub struct LaravelCompiler;

impl Shim for LaravelShim {
    type Sandbox = LaravelSandbox;

    fn name() -> &'static str {
        "laravel"
    }

    fn version() -> Version {
        version!()
    }

    fn compiler() -> impl Future<Output = Option<impl Compiler>> + Send {
        std::future::ready(Some(LaravelCompiler))
    }
}

impl Compiler for LaravelCompiler {
    fn cache_key(&self) -> impl Hash {
        (
            "containerd-shim-laravel",
            env!("CARGO_PKG_VERSION"),
            "wasmtime-51.0.1",
            std::env::consts::ARCH,
            std::env::consts::OS,
            "epoch-true-pooling-true",
        )
    }

    async fn compile(&self, layers: &[WasmLayer]) -> Result<Vec<Option<Vec<u8>>>> {
        let layers = layers.to_vec();
        tokio::task::spawn_blocking(move || {
            let mut out = Vec::with_capacity(layers.len());
            for layer in &layers {
                if layer.precompiled || !layer.layer.starts_with(&WASM_MAGIC) {
                    out.push(None);
                    continue;
                }
                let artifact = laravel_wasi_server::precompile_bytes(&layer.layer, None, true)
                    .map_err(|e| anyhow::anyhow!("{e:#}"))?;
                out.push(Some(artifact));
            }
            Ok(out)
        })
        .await
        .context("precompile task panicked")?
    }
}

/// Builds a [`ServerConfig`] from OCI container `envs` and `args`, defaulting to
/// container-friendly values (`0.0.0.0:8080`, cgroup-aware `--threads auto`)
/// unless explicitly overridden via `LARAVEL_WASI_*` or CLI flags.
///
/// Non-`LARAVEL_WASI_*` container environment variables (such as `APP_KEY`,
/// `APP_URL`, `APP_ENV`, `DATABASE_URL`) are forwarded into `config.envs` so
/// Laravel receives Kubernetes `env:` / `Secret` configuration automatically.
///
/// # Errors
///
/// Returns an error if any environment variable or CLI flag is invalid, or if
/// `--tenant` / `--precompile` is passed inside the containerd shim.
pub fn config_from_oci(envs: &[String], args: &[String]) -> Result<ServerConfig> {
    let mut base_envs = vec![
        "LARAVEL_WASI_ADDR=0.0.0.0:8080".to_owned(),
        "LARAVEL_WASI_THREADS=auto".to_owned(),
    ];
    base_envs.extend(envs.iter().cloned());

    // In OCI container specs, `args[0]` is typically the Wasm entrypoint path
    // (e.g. `/core.wasm`); pass only trailing flag arguments to the server parser
    // unless `args[0]` itself is a flag.
    let flag_args: Vec<String> = match args.first() {
        Some(first) if first.starts_with('-') => args.to_vec(),
        Some(_) => args[1..].to_vec(),
        None => Vec::new(),
    };

    let config = ServerConfig::from_env_and_args(&base_envs, flag_args, true)
        .map_err(|e| anyhow::anyhow!("{e:#}"))?;
    if !config.tenants.is_empty() {
        bail!(
            "--tenant is not allowed inside containerd-shim-laravel; containerd shims only execute validated container Wasm modules"
        );
    }
    if config.precompile.is_some() {
        bail!("--precompile is not allowed inside containerd-shim-laravel");
    }
    Ok(config)
}

fn validate_wasm_file(path: &Path) -> Result<()> {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cwasm"))
    {
        bail!(
            "refusing precompiled .cwasm file {} from container image rootfs; only trusted node-side AOT cache artifacts are allowed",
            path.display()
        );
    }
    let mut file =
        File::open(path).with_context(|| format!("module not found at {}", path.display()))?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .with_context(|| format!("failed to read header of {}", path.display()))?;
    if magic == WASM_MAGIC {
        return Ok(());
    }
    bail!(
        "{} is not a valid WebAssembly module (expected \\0asm header)",
        path.display()
    )
}

fn validate_precompiled_config(config: &ServerConfig) -> Result<()> {
    if matches!(config.epoch_mode, EpochMode::Disabled) {
        bail!(
            "precompiled OCI Wasm layers are compiled with epoch interruption enabled and cannot be combined with --no-epoch"
        );
    }
    Ok(())
}

fn resolve_file_module(
    envs: &[String],
    args: &[String],
    entrypoint_path: &Path,
) -> Result<Option<PathBuf>> {
    let config = config_from_oci(envs, args)?;
    if let Some(explicit) = config.module_path {
        Ok(Some(explicit))
    } else if !entrypoint_path.as_os_str().is_empty() {
        Ok(Some(entrypoint_path.to_path_buf()))
    } else {
        Ok(None)
    }
}

impl Sandbox for LaravelSandbox {
    fn can_handle(&self, ctx: &impl RuntimeContext) -> impl Future<Output = Result<()>> + Send {
        let result = match ctx.entrypoint().source {
            Source::Oci(_) => Ok(()),
            Source::File(path) => match resolve_file_module(ctx.envs(), ctx.args(), &path) {
                Ok(Some(resolved)) => validate_wasm_file(&resolved),
                Ok(None) => Ok(()),
                Err(err) => Err(err),
            },
        };
        std::future::ready(result)
    }

    async fn run_wasi(&self, ctx: &impl RuntimeContext) -> Result<i32> {
        let config = config_from_oci(ctx.envs(), ctx.args())?;
        let source = match ctx.entrypoint().source {
            Source::Oci(_) => {
                let bytes = ctx.entrypoint().source.as_bytes()?.into_owned();
                let precompiled = ctx.entrypoint().source.is_precompiled()?;
                if precompiled {
                    validate_precompiled_config(&config)?;
                }
                ModuleSource::Bytes { bytes, precompiled }
            }
            Source::File(path) => {
                let resolved = resolve_file_module(ctx.envs(), ctx.args(), &path)?
                    .context("containerd-shim-laravel requires a Wasm entrypoint module")?;
                validate_wasm_file(&resolved)?;
                ModuleSource::File(resolved)
            }
        };

        tokio::task::spawn_blocking(move || {
            laravel_wasi_server::run_with_source(config, Some(&source))
                .map_err(|e| anyhow::anyhow!("{e:#}"))
        })
        .await
        .context("laravel-wasi-server task panicked")??;

        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_from_oci_applies_container_defaults_overrides_and_laravel_envs() {
        let envs = vec![
            "LARAVEL_WASI_ADMIN_ADDR=0.0.0.0:9090".to_owned(),
            "LARAVEL_WASI_ASSETS=/pkg=/public/pkg".to_owned(),
            "APP_ENV=production".to_owned(),
            "APP_KEY=base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
        ];
        let args = vec![
            "/core.wasm".to_owned(),
            "--threads".to_owned(),
            "2".to_owned(),
        ];
        let cfg = config_from_oci(&envs, &args).expect("valid OCI config");
        assert_eq!(cfg.listen.to_string(), "0.0.0.0:8080");
        assert_eq!(
            cfg.admin_addr.map(|a| a.to_string()).as_deref(),
            Some("0.0.0.0:9090")
        );
        assert_eq!(cfg.threads, 2);
        assert_eq!(cfg.assets.len(), 1);
        assert_eq!(cfg.assets[0].prefix, "/pkg");
        assert_eq!(cfg.assets[0].dir, PathBuf::from("/public/pkg"));
        assert!(
            cfg.envs
                .iter()
                .any(|(k, v)| k == "APP_ENV" && v == "production"),
            "Laravel app env vars should be forwarded to the guest"
        );
        assert!(
            !cfg.envs.iter().any(|(k, _)| k.starts_with("LARAVEL_WASI_")),
            "host-only LARAVEL_WASI_* vars should not leak into guest env"
        );
    }

    #[test]
    fn config_from_oci_allows_leading_flag_args() {
        let args = vec!["--threads".to_owned(), "1".to_owned()];
        let cfg = config_from_oci(&[], &args).expect("valid leading flags");
        assert_eq!(cfg.threads, 1);
    }

    #[tokio::test]
    async fn compiler_precompiles_core_wasm_layers_and_skips_precompiled() {
        let minimal_wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let compiler = LaravelCompiler;
        let raw_layer = WasmLayer {
            config: dummy_descriptor(),
            precompiled: false,
            layer: minimal_wasm,
        };
        let already = WasmLayer {
            config: dummy_descriptor(),
            precompiled: true,
            layer: b"\x7fELF".to_vec(),
        };
        let artifacts = compiler
            .compile(&[raw_layer, already])
            .await
            .expect("compile layers");
        assert_eq!(artifacts.len(), 2);
        assert!(
            artifacts[0]
                .as_deref()
                .is_some_and(|b| b.starts_with(&ELF_MAGIC)),
            "raw core wasm layer should compile to ELF .cwasm"
        );
        assert!(
            artifacts[1].is_none(),
            "already-precompiled layer should be skipped"
        );
    }

    #[test]
    fn validate_wasm_file_accepts_wasm_and_rejects_cwasm_and_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wasm_path = dir.path().join("app.wasm");
        let cwasm_path = dir.path().join("app.cwasm");
        let elf_as_wasm = dir.path().join("fake.wasm");
        let bad_path = dir.path().join("readme.txt");

        std::fs::write(&wasm_path, [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00])
            .expect("write wasm");
        std::fs::write(&cwasm_path, b"\x7fELF\x02\x01\x01\x00").expect("write cwasm");
        std::fs::write(&elf_as_wasm, b"\x7fELF\x02\x01\x01\x00").expect("write elf");
        std::fs::write(&bad_path, b"not wasm").expect("write txt");

        validate_wasm_file(&wasm_path).expect("wasm magic should pass");
        validate_wasm_file(&cwasm_path)
            .expect_err("untrusted .cwasm in image rootfs must be rejected");
        validate_wasm_file(&elf_as_wasm).expect_err("ELF disguised as .wasm must be rejected");
        validate_wasm_file(&bad_path).expect_err("plain text must fail");
    }

    #[test]
    fn precompiled_oci_layer_rejects_no_epoch_and_allows_default_and_epoch_path() {
        let default_cfg = config_from_oci(&[], &["/core.wasm".to_owned()]).expect("default");
        validate_precompiled_config(&default_cfg).expect("default epoch=always should pass");

        let epoch_path_cfg = config_from_oci(
            &[],
            &[
                "/core.wasm".to_owned(),
                "--epoch-path".to_owned(),
                "/api".to_owned(),
            ],
        )
        .expect("epoch-path");
        validate_precompiled_config(&epoch_path_cfg)
            .expect("epoch-path uses single epoch-enabled engine for .cwasm");

        let no_epoch_cfg =
            config_from_oci(&[], &["/core.wasm".to_owned(), "--no-epoch".to_owned()])
                .expect("no-epoch");
        validate_precompiled_config(&no_epoch_cfg)
            .expect_err("--no-epoch must be rejected for precompiled layer");
    }

    #[test]
    fn config_from_oci_rejects_tenant_and_precompile_flags() {
        let tenant_err = config_from_oci(
            &[],
            &[
                "/core.wasm".to_owned(),
                "--tenant".to_owned(),
                "a.local=/evil.cwasm".to_owned(),
            ],
        );
        assert!(tenant_err.is_err(), "--tenant must be rejected by shim");

        let precompile_err = config_from_oci(
            &[],
            &[
                "/core.wasm".to_owned(),
                "--precompile".to_owned(),
                "/tmp/out.cwasm".to_owned(),
            ],
        );
        assert!(
            precompile_err.is_err(),
            "--precompile must be rejected by shim"
        );
    }

    #[test]
    fn resolve_file_module_prefers_env_override_over_leading_flag_entrypoint() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wasm_path = dir.path().join("override.wasm");
        std::fs::write(&wasm_path, [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00])
            .expect("write wasm");

        let envs = vec![format!("LARAVEL_WASI_MODULE={}", wasm_path.display())];
        let args = vec!["--threads".to_owned(), "2".to_owned()];
        // When args[0] is a flag, runwasi's Source::File passes "--threads" as the path;
        // resolve_file_module must select LARAVEL_WASI_MODULE instead of failing on "--threads".
        let resolved = resolve_file_module(&envs, &args, Path::new("--threads"))
            .expect("resolve succeeds")
            .expect("resolved module path");
        assert_eq!(resolved, wasm_path);
        validate_wasm_file(&resolved).expect("override wasm validates");
    }

    fn dummy_descriptor() -> oci_spec::image::Descriptor {
        let digest = oci_spec::image::Digest::try_from(format!("sha256:{:064x}", 0_u64))
            .expect("valid sha256 digest");
        oci_spec::image::Descriptor::new(
            oci_spec::image::MediaType::Other("application/wasm".to_owned()),
            8,
            digest,
        )
    }
}
