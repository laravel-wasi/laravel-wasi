//! `laravel-wasi serve` — builds and serves the application locally with the embedded Wasmtime
//! host, watching `[build].watch` paths for changes and rebuilding automatically.

use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use laravel_wasi_host_core::{Host, shutdown_signal};
use laravel_wasi_manifest::{BuildProfile, Manifest, TargetKind};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::build::{self, BuildPlan};
use crate::project_env::ProjectEnv;
use crate::{find_manifest, parse_env_arg};

const USAGE: &str = "\
Usage: laravel-wasi serve [options]

Builds the WASI component (unless --no-build) and serves it with the embedded
laravel-wasi host. Watches [build].watch paths for changes and reloads.
Manifest variables read their host sources from this process's environment,
then from the .env file beside laravel.toml; other .env entries reach the guest.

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
    let overrides = PlanOverrides {
        profile: profile_override,
        features,
    };
    let mut plan = overrides.plan(&manifest_path)?;
    // Before the first build, which can take minutes: a file saved during it is then a change.
    let baseline =
        watch_enabled.then(|| snapshot_tree(&read_watch_paths(&manifest_path, &plan.project_dir)));

    if initial_build {
        println!("Building WASI component...");
        plan = build_component(plan)?;
    }

    if !watch_enabled {
        let host = load_host(&manifest_path, &plan, &env, network, initial_build)?;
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

    let launch = Launch {
        plan,
        built_artifact: initial_build,
        baseline,
    };
    serve_with_watch(&manifest_path, &overrides, launch, listen, &env, network).await
}

/// What `serve` starts watching with.
struct Launch {
    plan: BuildPlan,
    /// Whether this run built the component, so its own output is the one to load.
    built_artifact: bool,
    /// The watched files as they were before the first build.
    baseline: Option<Snapshot>,
}

/// The build options given on the command line. Each rebuild applies them to the manifest as it is
/// then, so an edited `app.component` or `[build]` is picked up.
#[derive(Debug, Clone)]
struct PlanOverrides {
    profile: Option<BuildProfile>,
    features: Option<String>,
}

impl PlanOverrides {
    fn plan(&self, manifest_path: &Path) -> Result<BuildPlan, String> {
        build::resolve_plan(
            Some(manifest_path),
            Some(TargetKind::Wasi),
            self.profile,
            self.features.clone(),
        )
    }
}

async fn serve_with_watch(
    manifest_path: &Path,
    overrides: &PlanOverrides,
    launch: Launch,
    listen: SocketAddr,
    env: &[(String, String)],
    network: bool,
) -> Result<(), String> {
    let Launch {
        mut plan,
        mut built_artifact,
        baseline,
    } = launch;
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });

    let watch_paths = read_watch_paths(manifest_path, &plan.project_dir);
    let mut last_snapshot = baseline.unwrap_or_else(|| snapshot_tree(&watch_paths));

    loop {
        if *shutdown_rx.borrow() {
            return Ok(());
        }

        let host = match load_host(manifest_path, &plan, env, network, built_artifact) {
            Ok(h) => h,
            Err(err) => {
                eprintln!("laravel-wasi serve: {err}");
                eprintln!("Waiting for file changes to retry...");
                if !wait_for_change(&watch_paths, &mut last_snapshot, &mut shutdown_rx).await {
                    return Ok(());
                }
                match rebuild(manifest_path, overrides, &mut plan).await {
                    Ok(()) => built_artifact = true,
                    Err(err) => eprintln!("laravel-wasi serve: rebuild failed: {err}"),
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
        if let Err(err) = rebuild(manifest_path, overrides, &mut plan).await {
            eprintln!("laravel-wasi serve: rebuild failed: {err}");
            eprintln!("Waiting for next change...");
            if !wait_for_change(&watch_paths, &mut last_snapshot, &mut shutdown_rx).await {
                return Ok(());
            }
            // A failure here is shown too, or the last build would be served without a word.
            match rebuild(manifest_path, overrides, &mut plan).await {
                Ok(()) => built_artifact = true,
                Err(err) => {
                    eprintln!("laravel-wasi serve: rebuild failed: {err}");
                    eprintln!("Serving the last successful build.");
                }
            }
        } else {
            built_artifact = true;
        }
    }
}

/// Builds the component, and returns the plan with the path it ended up at. That isn't always the one it
/// had: a component that can't be copied there stays where Cargo built it.
fn build_component(mut plan: BuildPlan) -> Result<BuildPlan, String> {
    if let Some(built) = build::execute(&plan)? {
        plan.expected_artifact = Some(built);
    }
    Ok(plan)
}

/// Resolves the plan again from the manifest as it is now, then builds it. When that fails, the plan stays
/// the one of the last build.
async fn rebuild(
    manifest_path: &Path,
    overrides: &PlanOverrides,
    plan: &mut BuildPlan,
) -> Result<(), String> {
    let next = overrides.plan(manifest_path)?;
    *plan = tokio::task::spawn_blocking(move || build_component(next))
        .await
        .map_err(|e| format!("build task panicked: {e}"))??;
    Ok(())
}

fn load_host(
    manifest_path: &Path,
    plan: &BuildPlan,
    env: &[(String, String)],
    network: bool,
    use_built_artifact: bool,
) -> Result<Host, String> {
    let mut config = ProjectEnv::load(manifest_path).manifest_config(manifest_path, env)?;
    if network {
        config.options.network = true;
    }
    let component =
        component_to_load(plan, config.component, use_built_artifact).ok_or_else(|| {
            format!(
                "no `app.component` configured in `{}`",
                manifest_path.display()
            )
        })?;
    if !use_built_artifact {
        build::warn_if_outdated(&component);
    }
    Host::load(&component, config.options).map_err(|e| format!("{e:#}"))
}

/// After a build, the plan's artifact: the manifest's `app.component` when the profile is the
/// manifest's, or that profile's Cargo output. Otherwise, `app.component`.
fn component_to_load(
    plan: &BuildPlan,
    configured: Option<PathBuf>,
    use_built_artifact: bool,
) -> Option<PathBuf> {
    if use_built_artifact && plan.custom_command.is_none() {
        plan.expected_artifact.clone().or(configured)
    } else {
        configured.or_else(|| plan.expected_artifact.clone())
    }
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
        // A root is followed even when it is a link; links below it are not descended into.
        match fs::metadata(root) {
            Ok(meta) if meta.is_dir() => collect_dir(root, &mut out),
            Ok(_) => collect_path(root, &mut out),
            Err(_) => {}
        }
    }
    out
}

fn collect_dir(dir: &Path, out: &mut Snapshot) {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if matches!(name, "target" | ".git" | ".laravel" | "node_modules") {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            collect_path(&entry.path(), out);
        }
    }
}

/// Records a file, or a link as itself, and walks a directory. A link to a directory isn't
/// followed, so a link to an ancestor can't be walked again at every level; a link to a file
/// records that file too, so editing it is noticed.
fn collect_path(path: &Path, out: &mut Snapshot) {
    // A SQLite database, or its journal: the application writes them while it is served.
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let name = ["-wal", "-shm", "-journal"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(name);
    if name.ends_with(".sqlite") || name.ends_with(".sqlite3") || name.ends_with(".db") {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_symlink() {
        let linked = fs::metadata(path)
            .ok()
            .filter(std::fs::Metadata::is_file)
            .map_or((0, None), |target| (target.len(), target.modified().ok()));
        out.insert(
            path.to_path_buf(),
            (linked.0, meta.modified().ok().max(linked.1)),
        );
    } else if meta.is_file() {
        out.insert(path.to_path_buf(), (meta.len(), meta.modified().ok()));
    } else if meta.is_dir() {
        collect_dir(path, out);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "laravel-wasi-cli-serve-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest(component: &str) -> String {
        format!("[app]\nname = 'reload'\ncomponent = '{component}'\n[build]\nprofile = 'release'\n")
    }

    #[test]
    fn a_rebuild_loads_the_component_the_manifest_names_now() {
        let dir = temp_dir("reload");
        let path = dir.join("laravel.toml");
        fs::write(&path, manifest("build/first.wasm")).unwrap();
        let default = PlanOverrides {
            profile: None,
            features: None,
        };
        let dev = PlanOverrides {
            profile: Some(BuildProfile::Dev),
            features: Some("extra".into()),
        };
        let plan = default.plan(&path).unwrap();
        assert_eq!(
            component_to_load(&plan, None, true),
            Some(dir.join("build/first.wasm"))
        );

        // As `rebuild` does on a change.
        fs::write(&path, manifest("build/second.wasm")).unwrap();
        let plan = default.plan(&path).unwrap();
        let dev_plan = dev.plan(&path).unwrap();
        // The manifest's profile serves its `app.component`, as it is now.
        assert_eq!(
            component_to_load(&plan, None, true),
            Some(dir.join("build/second.wasm"))
        );
        // Another profile serves its own Cargo output, with the overrides kept.
        assert_eq!(
            component_to_load(&dev_plan, None, true),
            Some(dir.join("target/wasm32-wasip2/debug/second.wasm"))
        );
        assert_eq!(dev_plan.features.as_deref(), Some("extra"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_rebuild_that_fails_keeps_what_was_built_last() {
        let dir = temp_dir("failed-rebuild");
        let path = dir.join("laravel.toml");
        let command = |command: &str| format!("{}command = '{command}'\n", manifest("app.wasm"));
        fs::write(&path, command("touch app.wasm")).unwrap();
        let overrides = PlanOverrides {
            profile: None,
            features: None,
        };
        let mut plan = overrides.plan(&path).unwrap();
        rebuild(&path, &overrides, &mut plan).await.unwrap();
        assert_eq!(plan.expected_artifact, Some(dir.join("app.wasm")));

        // As for a component that couldn't be copied to its place.
        plan.expected_artifact = Some(dir.join("elsewhere/app.wasm"));
        let last = plan.expected_artifact.clone();
        fs::write(&path, command("exit 1")).unwrap();
        rebuild(&path, &overrides, &mut plan).await.unwrap_err();
        assert_eq!(plan.expected_artifact, last);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_database_that_the_application_writes_is_no_change() {
        let dir = temp_dir("database");
        for file in ["users.rs", "app.sqlite", "app.sqlite-wal", "app.sqlite-shm"] {
            fs::write(dir.join(file), "").unwrap();
        }
        let snapshot = snapshot_tree(std::slice::from_ref(&dir));
        assert_eq!(
            snapshot.into_keys().collect::<Vec<_>>(),
            [dir.join("users.rs")]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_an_ancestor_is_recorded_but_not_walked() {
        let dir = temp_dir("links");
        fs::create_dir_all(dir.join("src/nested")).unwrap();
        fs::write(dir.join("src/nested/lib.rs"), "fn main() {}").unwrap();
        fs::write(dir.join("shared.rs"), "fn shared() {}").unwrap();
        std::os::unix::fs::symlink(&dir, dir.join("src/nested/up")).unwrap();
        std::os::unix::fs::symlink(dir.join("shared.rs"), dir.join("src/shared.rs")).unwrap();

        let snapshot = snapshot_tree(&[dir.join("src")]);
        let mut paths: Vec<_> = snapshot.keys().cloned().collect();
        paths.sort();
        assert_eq!(
            paths,
            [
                dir.join("src/nested/lib.rs"),
                dir.join("src/nested/up"),
                dir.join("src/shared.rs"),
            ]
        );
        // A linked file is recorded with its target's size, so an edit to it is noticed.
        assert_eq!(snapshot[&dir.join("src/shared.rs")].0, 14);

        let _ = fs::remove_dir_all(&dir);
    }
}
