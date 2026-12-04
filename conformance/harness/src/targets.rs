use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use laravel_wasi_host_core::{Host, ManifestConfig};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};

use crate::http_client::HttpClient;
use crate::report::TargetReport;
use crate::suite;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Native,
    Host,
    Spin,
    Workerd,
}

impl TargetKind {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "native" => Ok(Self::Native),
            "host" => Ok(Self::Host),
            "spin" => Ok(Self::Spin),
            "workerd" | "workers" => Ok(Self::Workerd),
            other => Err(format!(
                "unknown target '{other}' (expected native, host, spin, or workerd)"
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Host => "host",
            Self::Spin => "spin",
            Self::Workerd => "workerd",
        }
    }

    pub fn all() -> Vec<Self> {
        vec![Self::Native, Self::Host, Self::Spin, Self::Workerd]
    }
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub repo_root: PathBuf,
    pub no_build: bool,
}

pub async fn run_target(target: TargetKind, opts: &RunOptions) -> TargetReport {
    match target {
        TargetKind::Native => run_native(opts).await,
        TargetKind::Host => run_host(opts).await,
        TargetKind::Spin => run_spin(opts).await,
        TargetKind::Workerd => run_workerd(opts).await,
    }
}

fn free_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("failed to allocate port: {e}"))?;
    Ok(listener
        .local_addr()
        .map_err(|e| format!("failed to inspect local addr: {e}"))?
        .port())
}

async fn wait_for_ready(base_url: &str, timeout: Duration) -> Result<(), String> {
    let client = HttpClient::new(base_url);
    let deadline = Instant::now() + timeout;
    let mut last_err = String::from("timed out waiting for server");
    while Instant::now() < deadline {
        match client.get("/up").await {
            Ok(resp) if resp.status.is_success() => return Ok(()),
            Ok(resp) => {
                last_err = format!("/up returned {}", resp.status);
            }
            Err(e) => {
                last_err = e;
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    Err(format!("server at {base_url} not ready: {last_err}"))
}

async fn run_command(mut cmd: Command, label: &str) -> Result<(), String> {
    let status = cmd
        .status()
        .await
        .map_err(|e| format!("failed to run {label}: {e}"))?;
    if !status.success() {
        return Err(format!("{label} exited with {status}"));
    }
    Ok(())
}

fn find_wasi_sdk(repo_root: &Path) -> Option<PathBuf> {
    if let Ok(path) = std::env::var("WASI_SDK_PATH") {
        let p = PathBuf::from(path);
        if p.join("bin/clang").exists() {
            return Some(p);
        }
    }
    let local = repo_root.join(".wasi-sdk");
    if local.join("bin/clang").exists() {
        return Some(local);
    }
    None
}

fn find_spin_bin(repo_root: &Path) -> Option<PathBuf> {
    let local = repo_root.join(".spin/spin");
    if local.exists() {
        return Some(local);
    }
    if which("spin") {
        return Some(PathBuf::from("spin"));
    }
    None
}

fn which(bin: &str) -> bool {
    std::process::Command::new(bin)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

async fn ensure_wasi_component(opts: &RunOptions) -> Result<PathBuf, String> {
    let app_dir = opts.repo_root.join("conformance/app");
    let artifact = app_dir.join("target/wasm32-wasip2/release/laravel-wasi-conformance-app.wasm");
    if opts.no_build {
        if artifact.exists() {
            return Ok(artifact);
        }
        return Err(format!(
            "--no-build requested, but WASI component not found at {}",
            artifact.display()
        ));
    }

    let mut cmd = Command::new("cargo");
    cmd.current_dir(&app_dir)
        .args(["build", "--release", "--target", "wasm32-wasip2"]);

    let existing_flags = std::env::var("RUSTFLAGS").unwrap_or_default();
    let rustflags = if existing_flags.contains("tokio_unstable") {
        existing_flags
    } else if existing_flags.is_empty() {
        "--cfg tokio_unstable".to_string()
    } else {
        format!("{existing_flags} --cfg tokio_unstable")
    };
    cmd.env("RUSTFLAGS", rustflags);

    if let Some(sdk) = find_wasi_sdk(&opts.repo_root) {
        cmd.env("CC_wasm32_wasip2", sdk.join("bin/clang"));
        cmd.env("AR_wasm32_wasip2", sdk.join("bin/llvm-ar"));
    }

    run_command(cmd, "cargo build --release --target wasm32-wasip2").await?;
    if !artifact.exists() {
        return Err(format!(
            "expected WASI component at {} after build",
            artifact.display()
        ));
    }
    Ok(artifact)
}

/// A file for a target server's output, as its stdout and stderr, and where it is.
fn server_log(target: &str) -> (Stdio, Stdio, PathBuf) {
    let path = std::env::temp_dir().join(format!(
        "laravel-wasi-conformance-{target}-{}.log",
        std::process::id()
    ));
    let pair = std::fs::File::create(&path).and_then(|file| Ok((file.try_clone()?, file)));
    match pair {
        Ok((stdout, stderr)) => (stdout.into(), stderr.into(), path),
        Err(_) => (Stdio::null(), Stdio::null(), path),
    }
}

/// Why a target server wasn't ready, after printing the end of what it wrote: the report repeats
/// its reason for every case, so the output goes to stderr once.
fn not_ready(target: &str, reason: String, log: &Path) -> String {
    let output = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = output.lines().collect();
    if lines.is_empty() {
        return format!("{reason} (the {target} server wrote nothing)");
    }
    eprintln!("--- the {target} server's output ---");
    for line in &lines[lines.len().saturating_sub(40)..] {
        eprintln!("{line}");
    }
    eprintln!("--- end of the {target} server's output ---");
    format!("{reason} (the {target} server's output is on stderr)")
}

/// Stops a target server and removes its log. It is asked to stop first, so a wrapper such as
/// `npx wrangler dev` stops the processes it started, and killed if it hasn't a few seconds later.
async fn kill_child(child: &mut Child, log: &Path) {
    #[cfg(unix)]
    if let Some(id) = child.id() {
        let asked = std::process::Command::new("kill")
            .args(["-TERM", &id.to_string()])
            .status();
        if asked.is_ok_and(|status| status.success()) {
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
    let _ = std::fs::remove_file(log);
}

async fn run_native(opts: &RunOptions) -> TargetReport {
    let app_dir = opts.repo_root.join("conformance/app");
    let bin = app_dir.join("target/release/laravel-wasi-conformance-app");
    if opts.no_build {
        if !bin.exists() {
            return TargetReport::failed_target(
                "native",
                format!(
                    "--no-build requested, but native binary not found at {}",
                    bin.display()
                ),
                &suite::case_ids(),
            );
        }
    } else {
        let mut build = Command::new("cargo");
        build.current_dir(&app_dir).args(["build", "--release"]);
        if let Err(err) = run_command(build, "cargo build --release (native)").await {
            return TargetReport::failed_target(
                "native",
                format!("build failed: {err}"),
                &suite::case_ids(),
            );
        }
    }

    let port = match free_port() {
        Ok(p) => p,
        Err(err) => return TargetReport::failed_target("native", err, &suite::case_ids()),
    };

    let (log_out, log_err, log) = server_log("native");
    let mut child = match Command::new(&bin)
        .current_dir(&app_dir)
        .arg("serve")
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .env("APP_NAME", "Laravel WASI Conformance")
        .env("APP_ENV", "testing")
        .env("APP_DEBUG", "false")
        .env(
            "APP_KEY",
            "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        )
        .env("CACHE_STORE", "memory")
        .env("SESSION_DRIVER", "cookie")
        .stdout(log_out)
        .stderr(log_err)
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            return TargetReport::failed_target(
                "native",
                format!("failed to spawn native binary: {err}"),
                &suite::case_ids(),
            );
        }
    };

    let base_url = format!("http://127.0.0.1:{port}");
    let ready = wait_for_ready(&base_url, Duration::from_secs(20)).await;
    let report = match ready {
        Ok(()) => TargetReport {
            target: "native".to_string(),
            skipped: false,
            skip_reason: None,
            cases: suite::run_all(&base_url).await,
        },
        Err(err) => TargetReport::failed_target(
            "native",
            not_ready("native", err, &log),
            &suite::case_ids(),
        ),
    };

    kill_child(&mut child, &log).await;
    report
}

async fn run_host(opts: &RunOptions) -> TargetReport {
    let artifact = match ensure_wasi_component(opts).await {
        Ok(path) => path,
        Err(err) => {
            return TargetReport::failed_target(
                "host",
                format!("WASI build failed: {err}"),
                &suite::case_ids(),
            );
        }
    };

    let manifest_path = opts.repo_root.join("conformance/app/laravel.toml");
    let config = match ManifestConfig::from_file(&manifest_path, &[]) {
        Ok(c) => c,
        Err(err) => {
            return TargetReport::failed_target(
                "host",
                format!("failed to load {}: {err}", manifest_path.display()),
                &suite::case_ids(),
            );
        }
    };

    let component = config.component.unwrap_or(artifact);
    let host = match Host::load(&component, config.options) {
        Ok(h) => h,
        Err(err) => {
            return TargetReport::failed_target(
                "host",
                format!("failed to load WASI component into host: {err}"),
                &suite::case_ids(),
            );
        }
    };

    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(err) => {
            return TargetReport::failed_target(
                "host",
                format!("failed to bind listener: {err}"),
                &suite::case_ids(),
            );
        }
    };
    let port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(err) => {
            return TargetReport::failed_target(
                "host",
                format!("failed to get local_addr: {err}"),
                &suite::case_ids(),
            );
        }
    };

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let _ = host
            .serve(listener, async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let base_url = format!("http://127.0.0.1:{port}");
    let ready = wait_for_ready(&base_url, Duration::from_secs(15)).await;
    let report = match ready {
        Ok(()) => TargetReport {
            target: "host".to_string(),
            skipped: false,
            skip_reason: None,
            cases: suite::run_all(&base_url).await,
        },
        Err(err) => TargetReport::failed_target("host", err, &suite::case_ids()),
    };

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    report
}

async fn run_spin(opts: &RunOptions) -> TargetReport {
    let Some(spin_bin) = find_spin_bin(&opts.repo_root) else {
        return TargetReport::skipped(
            "spin",
            "spin CLI not found (run `just setup` or install spin)",
            &suite::case_ids(),
        );
    };

    if let Err(err) = ensure_wasi_component(opts).await {
        return TargetReport::failed_target(
            "spin",
            format!("WASI build failed: {err}"),
            &suite::case_ids(),
        );
    }

    let port = match free_port() {
        Ok(p) => p,
        Err(err) => return TargetReport::failed_target("spin", err, &suite::case_ids()),
    };

    let app_dir = opts.repo_root.join("conformance/app");
    let (log_out, log_err, log) = server_log("spin");
    let mut child = match Command::new(&spin_bin)
        .current_dir(&app_dir)
        .args([
            "up",
            "-f",
            "spin.toml",
            "--listen",
            &format!("127.0.0.1:{port}"),
        ])
        .stdout(log_out)
        .stderr(log_err)
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            return TargetReport::failed_target(
                "spin",
                format!("failed to spawn spin: {err}"),
                &suite::case_ids(),
            );
        }
    };

    let base_url = format!("http://127.0.0.1:{port}");
    let ready = wait_for_ready(&base_url, Duration::from_secs(20)).await;
    let report = match ready {
        Ok(()) => TargetReport {
            target: "spin".to_string(),
            skipped: false,
            skip_reason: None,
            cases: suite::run_all(&base_url).await,
        },
        Err(err) => {
            TargetReport::failed_target("spin", not_ready("spin", err, &log), &suite::case_ids())
        }
    };

    kill_child(&mut child, &log).await;
    report
}

async fn run_workerd(opts: &RunOptions) -> TargetReport {
    if !which("npx") {
        return TargetReport::skipped(
            "workerd",
            "npx / Node.js not installed (required for `wrangler dev`)",
            &suite::case_ids(),
        );
    }

    let workers_dir = opts.repo_root.join("conformance/workers");
    let entry = workers_dir.join("build/worker/shim.mjs");

    if opts.no_build {
        if !entry.exists() {
            return TargetReport::failed_target(
                "workerd",
                format!(
                    "--no-build requested, but Worker bundle not found at {}",
                    entry.display()
                ),
                &suite::case_ids(),
            );
        }
    } else {
        if !which("worker-build") {
            return TargetReport::skipped(
                "workerd",
                "worker-build not installed (`cargo install worker-build`)",
                &suite::case_ids(),
            );
        }
        let mut build = Command::new("worker-build");
        build
            .current_dir(&workers_dir)
            .arg("--release")
            .env("RUSTFLAGS", "--cfg getrandom_backend=\"wasm_js\"");
        if let Err(err) = run_command(build, "worker-build --release").await {
            return TargetReport::failed_target(
                "workerd",
                format!("worker-build failed: {err}"),
                &suite::case_ids(),
            );
        }
        if !entry.exists() {
            return TargetReport::failed_target(
                "workerd",
                format!(
                    "expected Worker bundle at {} after worker-build",
                    entry.display()
                ),
                &suite::case_ids(),
            );
        }
    }

    let port = match free_port() {
        Ok(p) => p,
        Err(err) => return TargetReport::failed_target("workerd", err, &suite::case_ids()),
    };

    let (log_out, log_err, log) = server_log("workerd");
    let mut child = match Command::new("npx")
        .current_dir(&workers_dir)
        .args([
            "--yes",
            "wrangler",
            "dev",
            "--local",
            "--ip",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ])
        .stdout(log_out)
        .stderr(log_err)
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            return TargetReport::failed_target(
                "workerd",
                format!("failed to spawn wrangler dev: {err}"),
                &suite::case_ids(),
            );
        }
    };

    let base_url = format!("http://127.0.0.1:{port}");
    let ready = wait_for_ready(&base_url, Duration::from_secs(45)).await;
    let report = match ready {
        Ok(()) => TargetReport {
            target: "workerd".to_string(),
            skipped: false,
            skip_reason: None,
            cases: suite::run_all(&base_url).await,
        },
        Err(err) => TargetReport::failed_target(
            "workerd",
            not_ready("workerd", err, &log),
            &suite::case_ids(),
        ),
    };

    kill_child(&mut child, &log).await;
    report
}
