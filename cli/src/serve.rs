//! `laravel-wasi serve` — builds and serves the application locally with the embedded Wasmtime
//! host, watching `[build].watch` paths for changes and rebuilding automatically.

use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use laravel_wasi_host_core::{Host, ManifestConfig, shutdown_signal};
use laravel_wasi_manifest::{BuildProfile, Manifest, TargetKind};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::build::{self, BuildPlan};
use crate::{find_manifest, parse_env_arg};

const USAGE: &str = "\
Usage: laravel-wasi serve [options]

Builds the WASI component (unless --no-build) and serves it with the embedded
laravel-wasi host. Watches [build].watch paths for changes and reloads.

Options:
  --manifest <path>           Path to laravel.toml [default: ./laravel.toml]
  --listen <addr>             Listen address [default: 127.0.0.1:8000]
  --profile <dev|release>     Cargo build profile [default: laravel.toml or release]
  --features <list>           Comma-separated Cargo features to enable
  --watch                     Watch source files and rebuild on change [default]
  --no-watch                  Disable file watching
  --no-build                  Skip the initial build and serve the existing component
  --network                   Allow all outbound hosts
  --env <NAME[=value]>        Pass or override a guest environment variable (repeatable)
  -h, --help                  Show this help";

pub async fn run(args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return Ok(());
    }

    let mut manifest_override = None;
    let mut listen: SocketAddr = SocketAddr::from(([127, 0, 0, 1], 8000));
    let mut profile_override: Option<BuildProfile> = None;
    let mut features: Option<String> = None;
    let mut watch_enabled = true;
    let mut initial_build = true;
    let mut network = false;
    let mut env = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let next = |i: &mut usize, flag: &str| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("`{flag}` requires a value"))
        };
        match arg.as_str() {
            "--manifest" => manifest_override = Some(PathBuf::from(next(&mut i, "--manifest")?)),
            "--listen" => {
                let raw = next(&mut i, "--listen")?;
                listen = raw.parse().map_err(|_| {
                    format!("`{raw}` is not a valid socket address (e.g. 127.0.0.1:8000)")
                })?;
            }
            "--profile" => {
                let raw = next(&mut i, "--profile")?;
                profile_override = Some(build::parse_profile(&raw)?);
            }
            "--features" => features = Some(next(&mut i, "--features")?),
            "--watch" => watch_enabled = true,
            "--no-watch" => watch_enabled = false,
            "--no-build" => initial_build = false,
            "--network" => network = true,
            "--env" => env.push(parse_env_arg(&next(&mut i, "--env")?)?),
            other => return Err(format!("unknown option `{other}`\n\n{USAGE}")),
        }
        i += 1;
    }

    let manifest_path = find_manifest(manifest_override.as_deref())?;
    let plan = build::resolve_plan(
        Some(&manifest_path),
        Some(TargetKind::Wasi),
        profile_override,
        features,
    )?;

    let mut effective_env = load_dotenv(&plan.project_dir);
    for (k, v) in env {
        if let Some(existing) = effective_env.iter_mut().find(|(ek, _)| ek == &k) {
            existing.1 = v;
        } else {
            effective_env.push((k, v));
        }
    }

    if initial_build {
        println!("Building WASI component...");
        build::execute(&plan)?;
    }

    if !watch_enabled {
        let host = load_host(
            &manifest_path,
            &plan,
            &effective_env,
            network,
            initial_build,
        )?;
        let listener = TcpListener::bind(listen)
            .await
            .map_err(|e| format!("couldn't bind `{listen}`: {e}"))?;
        let bound = listener
            .local_addr()
            .map_err(|e| format!("couldn't read bound address: {e}"))?;
        println!("Serving on http://{bound}");
        return host
            .serve(listener, shutdown_signal())
            .await
            .map_err(|e| format!("{e:#}"));
    }

    serve_with_watch(
        &manifest_path,
        &plan,
        listen,
        &effective_env,
        network,
        initial_build,
    )
    .await
}

async fn serve_with_watch(
    manifest_path: &Path,
    plan: &BuildPlan,
    listen: SocketAddr,
    env: &[(String, String)],
    network: bool,
    mut built_artifact: bool,
) -> Result<(), String> {
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });

    let watch_paths = read_watch_paths(manifest_path, &plan.project_dir);
    let mut last_snapshot = snapshot_tree(&watch_paths);

    loop {
        if *shutdown_rx.borrow() {
            return Ok(());
        }

        let host = match load_host(manifest_path, plan, env, network, built_artifact) {
            Ok(h) => h,
            Err(err) => {
                eprintln!("laravel-wasi serve: {err}");
                eprintln!("Waiting for file changes to retry...");
                if !wait_for_change(&watch_paths, &mut last_snapshot, &mut shutdown_rx).await {
                    return Ok(());
                }
                if let Err(err) = rebuild(plan).await {
                    eprintln!("laravel-wasi serve: rebuild failed: {err}");
                }
                continue;
            }
        };

        let listener = TcpListener::bind(listen)
            .await
            .map_err(|e| format!("couldn't bind `{listen}`: {e}"))?;
        let bound = listener
            .local_addr()
            .map_err(|e| format!("couldn't read bound address: {e}"))?;
        println!("Serving on http://{bound} (watching for changes)");

        let (reload_tx, mut reload_rx) = watch::channel(false);
        let mut shutdown_for_watcher = shutdown_rx.clone();
        let watch_paths_clone = watch_paths.clone();
        let mut watcher_snapshot = last_snapshot.clone();
        let watcher = tokio::spawn(async move {
            let changed = wait_for_change(
                &watch_paths_clone,
                &mut watcher_snapshot,
                &mut shutdown_for_watcher,
            )
            .await;
            if changed {
                let _ = reload_tx.send(true);
            }
            watcher_snapshot
        });

        let mut shutdown_for_serve = shutdown_rx.clone();
        host.serve(listener, async move {
            tokio::select! {
                _ = shutdown_for_serve.wait_for(|v| *v) => {}
                _ = reload_rx.wait_for(|v| *v) => {}
            }
        })
        .await
        .map_err(|e| format!("{e:#}"))?;

        if *shutdown_rx.borrow() {
            watcher.abort();
            return Ok(());
        }

        if let Ok(updated) = watcher.await {
            last_snapshot = updated;
        }

        println!("Change detected, rebuilding...");
        if let Err(err) = rebuild(plan).await {
            eprintln!("laravel-wasi serve: rebuild failed: {err}");
            eprintln!("Waiting for next change...");
            if !wait_for_change(&watch_paths, &mut last_snapshot, &mut shutdown_rx).await {
                return Ok(());
            }
            if rebuild(plan).await.is_ok() {
                built_artifact = true;
            }
        } else {
            built_artifact = true;
        }
    }
}

async fn rebuild(plan: &BuildPlan) -> Result<(), String> {
    let plan = plan.clone();
    tokio::task::spawn_blocking(move || build::execute(&plan).map(|_| ()))
        .await
        .map_err(|e| format!("build task panicked: {e}"))?
}

fn load_host(
    manifest_path: &Path,
    plan: &BuildPlan,
    env: &[(String, String)],
    network: bool,
    use_built_artifact: bool,
) -> Result<Host, String> {
    let mut config = ManifestConfig::from_file(manifest_path, env).map_err(|e| format!("{e:#}"))?;
    if network {
        config.options.network = true;
    }
    let component = if use_built_artifact && plan.custom_command.is_none() {
        plan.expected_artifact.clone().or(config.component)
    } else {
        config.component.or_else(|| plan.expected_artifact.clone())
    }
    .ok_or_else(|| {
        format!(
            "no `app.component` configured in `{}`",
            manifest_path.display()
        )
    })?;
    Host::load(&component, config.options).map_err(|e| format!("{e:#}"))
}

fn load_dotenv(project_dir: &Path) -> Vec<(String, String)> {
    let Ok(contents) = fs::read_to_string(project_dir.join(".env")) else {
        return Vec::new();
    };
    let mut vars = Vec::new();
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || std::env::var_os(key).is_some() {
            continue;
        }
        let val = val.trim();
        let val = val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(val);
        vars.push((key.to_owned(), val.to_owned()));
    }
    vars
}

fn read_watch_paths(manifest_path: &Path, project_dir: &Path) -> Vec<PathBuf> {
    let paths = fs::read_to_string(manifest_path)
        .ok()
        .and_then(|s| Manifest::from_toml_str(&s).ok())
        .map(|m| m.build.watch)
        .unwrap_or_else(|| vec!["src".into(), "Cargo.toml".into(), "laravel.toml".into()]);
    paths.into_iter().map(|p| project_dir.join(p)).collect()
}

type Snapshot = BTreeMap<PathBuf, (u64, Option<SystemTime>)>;

fn snapshot_tree(roots: &[PathBuf]) -> Snapshot {
    let mut out = BTreeMap::new();
    for root in roots {
        collect_path(root, &mut out);
    }
    out
}

fn collect_path(path: &Path, out: &mut Snapshot) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.is_file() {
        out.insert(path.to_path_buf(), (meta.len(), meta.modified().ok()));
    } else if meta.is_dir() {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(name, "target" | ".git" | ".laravel" | "node_modules") {
            return;
        }
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                collect_path(&entry.path(), out);
            }
        }
    }
}

async fn wait_for_change(
    roots: &[PathBuf],
    last: &mut Snapshot,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> bool {
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            _ = shutdown_rx.wait_for(|v| *v) => return false,
            _ = tick.tick() => {
                let current = snapshot_tree(roots);
                if current != *last {
                    *last = current;
                    return true;
                }
            }
        }
    }
}
