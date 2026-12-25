//! `laravel-wasi build` — compiles an application for `wasi`, `workers`, or `native`.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use laravel_wasi_manifest::{BuildProfile, Manifest, TargetKind};

use crate::{find_manifest, find_wasi_sdk};

const USAGE: &str = "\
Usage: laravel-wasi build [options]

Builds the Laravel-WASI application for the selected target.

Options:
  --target <wasi|workers|native>  Target mode [default: laravel.toml build.default_target or wasi]
  --profile <dev|release>         Cargo profile [default: laravel.toml build.profile or release]
  --release                       Shorthand for --profile release
  --dev                           Shorthand for --profile dev
  --manifest <path>               Path to laravel.toml [default: ./laravel.toml]
  --features <list>               Comma-separated Cargo features to enable
  --dry-run                       Print the build command without running it
  -h, --help                      Show this help";

/// Resolved parameters for a build invocation.
#[derive(Debug, Clone)]
pub struct BuildPlan {
    pub project_dir: PathBuf,
    pub target: TargetKind,
    pub profile: BuildProfile,
    pub features: Option<String>,
    pub custom_command: Option<String>,
    pub expected_artifact: Option<PathBuf>,
}

pub fn run(args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return Ok(());
    }

    let mut target_override = None;
    let mut profile_override = None;
    let mut manifest_path = None;
    let mut features = None;
    let mut dry_run = false;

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
            "--target" => {
                let raw = next(&mut i, "--target")?;
                target_override = Some(parse_target(&raw)?);
            }
            "--profile" => {
                let raw = next(&mut i, "--profile")?;
                profile_override = Some(parse_profile(&raw)?);
            }
            "--release" => profile_override = Some(BuildProfile::Release),
            "--dev" => profile_override = Some(BuildProfile::Dev),
            "--manifest" => manifest_path = Some(PathBuf::from(next(&mut i, "--manifest")?)),
            "--features" => features = Some(next(&mut i, "--features")?),
            "--dry-run" => dry_run = true,
            flag => return Err(format!("unknown option `{flag}`\n\n{USAGE}")),
        }
        i += 1;
    }

    let plan = resolve_plan(
        manifest_path.as_deref(),
        target_override,
        profile_override,
        features,
    )?;

    if dry_run {
        let spec = build_command_spec(&plan)?;
        if spec.dir != plan.project_dir {
            println!("cd {}", shell_quoted(&spec.dir.display().to_string()));
        }
        let env = spec
            .env
            .iter()
            .map(|(key, value)| format!("{key}={}", shell_quoted(value)));
        let command = std::iter::once(&spec.program).chain(&spec.args);
        let line: Vec<String> = env.chain(command.map(|word| shell_quoted(word))).collect();
        println!("{}", line.join(" "));
        return Ok(());
    }

    let artifact = execute(&plan)?;
    if let Some(path) = artifact {
        let size_note = fs::metadata(&path)
            .map(|m| format!(" ({:.1} KiB)", m.len() as f64 / 1024.0))
            .unwrap_or_default();
        println!("Built {}{size_note}", path.display());
    } else {
        println!("Build succeeded ({:?}).", plan.target);
    }
    Ok(())
}

/// `text` as a shell reads it back, quoted only when it needs to be.
fn shell_quoted(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:=,@+".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Resolves a [`BuildPlan`] from `laravel.toml` (when present) and CLI overrides.
pub fn resolve_plan(
    manifest_override: Option<&Path>,
    target_override: Option<TargetKind>,
    profile_override: Option<BuildProfile>,
    features: Option<String>,
) -> Result<BuildPlan, String> {
    let manifest_file = match manifest_override {
        Some(path) => Some(find_manifest(Some(path))?),
        None => find_manifest(None).ok(),
    };

    let (project_dir, manifest) = match manifest_file {
        Some(path) => {
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("couldn't read `{}`: {e}", path.display()))?;
            let manifest = Manifest::from_toml_str(&text)
                .map_err(|e| format!("invalid `{}`: {e}", path.display()))?;
            let dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            (dir, Some(manifest))
        }
        None => (
            std::env::current_dir().map_err(|e| format!("couldn't read current directory: {e}"))?,
            None,
        ),
    };

    let target = target_override
        .or_else(|| manifest.as_ref().map(|m| m.build.default_target))
        .unwrap_or(TargetKind::Wasi);
    let profile = profile_override
        .or_else(|| manifest.as_ref().map(|m| m.build.profile))
        .unwrap_or(BuildProfile::Release);
    let custom_command = manifest.as_ref().and_then(|m| m.build.command.clone());

    let profile_dir = match profile {
        BuildProfile::Release => "release",
        BuildProfile::Dev => "debug",
    };

    let expected_artifact = match target {
        TargetKind::Wasi => {
            let use_manifest_component = custom_command.is_some()
                || manifest
                    .as_ref()
                    .is_some_and(|m| profile == m.build.profile);
            if use_manifest_component {
                manifest
                    .as_ref()
                    .and_then(|m| m.app.component.as_deref())
                    .map(|c| project_dir.join(c))
            } else {
                None
            }
            .or_else(|| {
                manifest.as_ref().map(|m| {
                    let file_name = m
                        .app
                        .component
                        .as_deref()
                        .and_then(|c| Path::new(c).file_name())
                        .and_then(|n| n.to_str())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("{}.wasm", m.app.name));
                    project_dir
                        .join("target/wasm32-wasip2")
                        .join(profile_dir)
                        .join(file_name)
                })
            })
        }
        TargetKind::Native => manifest.as_ref().map(|m| {
            project_dir
                .join("target")
                .join(profile_dir)
                .join(&m.app.name)
        }),
        TargetKind::Workers => Some(workers_dir(&project_dir).join("build/index.js")),
    };

    Ok(BuildPlan {
        project_dir,
        target,
        profile,
        features,
        custom_command,
        expected_artifact,
    })
}

/// Where a project's Worker is built: in its `workers/` crate, which wraps the application for
/// Cloudflare Workers, or in the project itself when it has none.
pub(crate) fn workers_dir(project_dir: &Path) -> PathBuf {
    let workers = project_dir.join("workers");
    if workers.join("Cargo.toml").is_file() && is_worker(&workers) {
        workers
    } else {
        project_dir.to_path_buf()
    }
}

/// Refuses a project without a crate that a Worker can be built from.
pub(crate) fn check_worker(project_dir: &Path) -> Result<(), String> {
    if is_worker(&workers_dir(project_dir)) {
        return Ok(());
    }
    let workers = project_dir.join("workers/Cargo.toml");
    if workers.is_file() {
        return Err(format!(
            "no Worker can be built from `{}`: its `[lib]` needs `crate-type = [\"cdylib\"]`",
            workers.display()
        ));
    }
    Err(format!(
        "`{}` has no `workers/` crate, which runs the application on Cloudflare Workers. \
         `laravel-wasi new` creates one: make a project of the same name in another directory, \
         then copy its `workers/` and the `laravel` dependencies of its Cargo.toml",
        project_dir.display()
    ))
}

fn read_cargo_manifest(dir: &Path) -> Option<toml::Table> {
    let text = fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    toml::from_str(&text).ok()
}

/// Whether the crate in `dir` is a library `worker-build` can build. One whose `Cargo.toml` can't be
/// read counts, which leaves it to `worker-build` to say what is wrong.
fn is_worker(dir: &Path) -> bool {
    let Some(manifest) = read_cargo_manifest(dir) else {
        return true;
    };
    ["crate-type", "crate_type"].iter().any(|key| {
        manifest
            .get("lib")
            .and_then(|lib| lib.get(key)?.as_array())
            .is_some_and(|types| types.iter().any(|kind| kind.as_str() == Some("cdylib")))
    })
}

/// `features` as the `workers/` crate takes them. One it doesn't have is the application's, which it
/// depends on, and one that both have goes to both.
fn worker_features(workers: &Path, features: &str) -> Result<String, String> {
    let manifest = read_cargo_manifest(workers).unwrap_or_default();
    let application = manifest
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .and_then(|dependencies| {
            dependencies.iter().find_map(|(name, dependency)| {
                let path = dependency.get("path")?.as_str()?;
                (path.trim_end_matches('/') == "..").then_some(name)
            })
        });
    let Some(application) = application else {
        return Ok(features.to_owned());
    };
    let project = read_cargo_manifest(&workers.join("..")).unwrap_or_default();
    let has = |manifest: &toml::Table, feature: &str| {
        manifest
            .get("features")
            .is_some_and(|features| features.get(feature).is_some())
    };
    let depends = |manifest: &toml::Table, name: &str| {
        manifest
            .get("dependencies")
            .is_some_and(|dependencies| dependencies.get(name).is_some())
    };
    let mut passed = Vec::new();
    for feature in features.split([',', ' ']).filter(|name| !name.is_empty()) {
        if let Some((dependency, _)) = feature.split_once('/') {
            let dependency = dependency.trim_end_matches('?');
            if depends(&project, dependency) && !depends(&manifest, dependency) {
                return Err(format!(
                    "`{feature}` can't be passed to a Worker's build, since only the application depends on \
                     `{dependency}`; give the application a feature that enables it, and pass that one"
                ));
            }
        }
        let own = feature.contains('/') || has(&manifest, feature);
        if own {
            passed.push(feature.to_owned());
        }
        if !own || has(&project, feature) {
            passed.push(format!("{application}/{feature}"));
        }
    }
    Ok(passed.join(","))
}

/// A resolved external build command, the directory it runs in, and its environment overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub dir: PathBuf,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Computes the command, arguments, and environment overrides for executing `plan`.
pub fn build_command_spec(plan: &BuildPlan) -> Result<CommandSpec, String> {
    if let Some(custom) = &plan.custom_command {
        if plan.features.is_some() {
            return Err(
                "`--features` can't be passed to the custom `build.command` in laravel.toml; \
                 enable the features in that command instead"
                    .to_owned(),
            );
        }
        return Ok(CommandSpec {
            dir: plan.project_dir.clone(),
            program: "sh".to_owned(),
            args: vec!["-c".to_owned(), custom.clone()],
            env: Vec::new(),
        });
    }

    let mut env_vars = Vec::new();
    match plan.target {
        TargetKind::Wasi => {
            let mut args = vec![
                "build".to_owned(),
                "--target".to_owned(),
                "wasm32-wasip2".to_owned(),
            ];
            if plan.profile == BuildProfile::Release {
                args.push("--release".to_owned());
            }
            if let Some(features) = &plan.features {
                args.push("--features".to_owned());
                args.push(features.clone());
            }

            let rustflags = append_rustflag(
                std::env::var("RUSTFLAGS").ok().as_deref(),
                "--cfg tokio_unstable",
            );
            env_vars.push(("RUSTFLAGS".to_owned(), rustflags));

            if let Some(sdk) = find_wasi_sdk(Some(&plan.project_dir)) {
                env_vars.push((
                    "CC_wasm32_wasip2".to_owned(),
                    sdk.join("bin/clang").display().to_string(),
                ));
                env_vars.push((
                    "AR_wasm32_wasip2".to_owned(),
                    sdk.join("bin/llvm-ar").display().to_string(),
                ));
            }
            Ok(CommandSpec {
                dir: plan.project_dir.clone(),
                program: "cargo".to_owned(),
                args,
                env: env_vars,
            })
        }
        TargetKind::Workers => {
            let dir = workers_dir(&plan.project_dir);
            let mut args = Vec::new();
            match plan.profile {
                BuildProfile::Release => args.push("--release".to_owned()),
                BuildProfile::Dev => args.push("--dev".to_owned()),
            }
            // worker-build passes what follows its own options to `cargo build`.
            if let Some(features) = &plan.features {
                args.push("--features".to_owned());
                args.push(worker_features(&dir, features)?);
            }
            let rustflags = append_rustflag(
                std::env::var("RUSTFLAGS").ok().as_deref(),
                "--cfg getrandom_backend=\"wasm_js\"",
            );
            env_vars.push(("RUSTFLAGS".to_owned(), rustflags));
            Ok(CommandSpec {
                dir,
                program: "worker-build".to_owned(),
                args,
                env: env_vars,
            })
        }
        TargetKind::Native => {
            let mut args = vec!["build".to_owned()];
            if plan.profile == BuildProfile::Release {
                args.push("--release".to_owned());
            }
            if let Some(features) = &plan.features {
                args.push("--features".to_owned());
                args.push(features.clone());
            }
            Ok(CommandSpec {
                dir: plan.project_dir.clone(),
                program: "cargo".to_owned(),
                args,
                env: env_vars,
            })
        }
    }
}

/// Executes `plan` and returns the expected artifact path if it exists.
pub fn execute(plan: &BuildPlan) -> Result<Option<PathBuf>, String> {
    let spec = build_command_spec(plan)?;
    if spec.program == "worker-build" {
        check_worker(&plan.project_dir)?;
    }
    // Found by looking, not named with `WASI_SDK_PATH`: say which, since it compiles the C code.
    if let Some((_, compiler)) = spec
        .env
        .iter()
        .find(|(name, value)| name == "CC_wasm32_wasip2" && value.contains(".wasi-sdk"))
        && std::env::var_os("WASI_SDK_PATH").is_none()
    {
        eprintln!("Using the C compiler `{compiler}` (set WASI_SDK_PATH to choose another)");
    }

    let mut cmd = Command::new(&spec.program);
    cmd.current_dir(&spec.dir).args(&spec.args);
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    let artifact = plan.expected_artifact.as_deref();
    let in_target_dir = artifact
        .filter(|_| spec.program == "cargo")
        .and_then(|artifact| within_target_dir(&plan.project_dir, artifact));
    if in_target_dir.is_some() {
        // Cargo then lists the files it makes on stdout, and prints everything else as it always does.
        cmd.arg("--message-format=json-render-diagnostics")
            .stdout(Stdio::piped());
    }

    let mut build = cmd.spawn().map_err(|e| {
        if plan.target == TargetKind::Workers && e.kind() == std::io::ErrorKind::NotFound {
            "couldn't find `worker-build`; install it with `cargo install worker-build --version 0.9.0 --locked`"
                .to_owned()
        } else {
            format!("couldn't run `{}`: {e}", spec.program)
        }
    })?;
    let messages = in_target_dir.zip(build.stdout.take());
    let built = messages.map(|(path, stdout)| made_by_cargo(BufReader::new(stdout), path));
    let status = build
        .wait()
        .map_err(|e| format!("couldn't run `{}`: {e}", spec.program))?;

    if !status.success() {
        return Err(format!(
            "`{} {}` exited with {status}",
            spec.program,
            spec.args.join(" ")
        ));
    }

    match (artifact, built) {
        (Some(artifact), Some(Some(built))) => {
            // The build itself succeeded, and its result is there to use, even in a read-only project.
            if let Err(e) = collect_artifact(&built, artifact) {
                eprintln!(
                    "Warning: couldn't copy `{}` to `{}`, where the other commands look for it: {e}",
                    built.display(),
                    artifact.display()
                );
                return Ok(Some(built));
            }
        }
        (Some(artifact), Some(None)) if artifact.is_file() => eprintln!(
            "Warning: this build didn't make `{}`, which is from an earlier one",
            artifact.display()
        ),
        _ => {}
    }

    // A `build.command` runs in the project, not in `workers/`, and may leave the Worker in either.
    // The newer one is the one it just built.
    let in_project = (plan.target == TargetKind::Workers && plan.custom_command.is_some())
        .then(|| plan.project_dir.join("build/index.js"));
    Ok(in_project
        .into_iter()
        .chain(plan.expected_artifact.clone())
        .filter(|path| path.is_file())
        .max_by_key(|path| fs::metadata(path).and_then(|file| file.modified()).ok()))
}

/// Copies what Cargo built to `artifact`, where `laravel.toml` has it and every other command and host
/// looks for it. Cargo builds elsewhere when `CARGO_TARGET_DIR`, its configuration or a workspace moves
/// its target directory.
fn collect_artifact(built: &Path, artifact: &Path) -> std::io::Result<()> {
    // Its own directory, however each path names it. A copy would empty the file.
    if let (Ok(built), Ok(artifact)) = (built.canonicalize(), artifact.canonicalize())
        && built == artifact
    {
        let _ = fs::remove_file(source_note(&artifact));
        return Ok(());
    }

    if let Some(dir) = artifact.parent() {
        fs::create_dir_all(dir)?;
    }
    // Renamed into place, so nobody reads half a file, under a name that no build running at the same
    // time uses. The time alone won't do: two copies can start within one tick of the clock.
    static COPIES: AtomicU64 = AtomicU64::new(0);
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mut partial = artifact.as_os_str().to_owned();
    partial.push(format!(
        ".{}-{}-{}.partial",
        std::process::id(),
        since_epoch.as_nanos(),
        COPIES.fetch_add(1, Ordering::Relaxed)
    ));
    let version = version(built)?;
    let copied = fs::copy(built, &partial).and_then(|_| fs::rename(&partial, artifact));
    if copied.is_err() {
        let _ = fs::remove_file(&partial);
    }
    copied?;

    fs::write(
        source_note(artifact),
        format!("{}\n{version}", built.display()),
    )
}

/// What tells one build of a file from another. That it's newer won't do: Cargo can bring back an earlier
/// build, with the time from back then.
fn version(file: &Path) -> std::io::Result<String> {
    let file = fs::metadata(file)?;
    let modified = file.modified()?.duration_since(UNIX_EPOCH);
    Ok(format!(
        "{} {}",
        modified.unwrap_or_default().as_nanos(),
        file.len()
    ))
}

/// The file next to a copied artifact that says which file it's a copy of, and which version of that.
fn source_note(artifact: &Path) -> PathBuf {
    let mut note = artifact.as_os_str().to_owned();
    note.push(".copied-from");
    note.into()
}

/// Warns when Cargo has built `artifact` again since it was copied, such as with `cargo build`, which
/// doesn't know of the copy.
pub(crate) fn warn_if_outdated(artifact: &Path) {
    let note = fs::read_to_string(source_note(artifact)).unwrap_or_default();
    let Some((built, copied)) = note.rsplit_once('\n') else {
        return;
    };
    if version(Path::new(built)).is_ok_and(|version| version != copied) {
        eprintln!(
            "Warning: `{built}` has changed since it was copied to `{}`, which this command uses; \
             `laravel-wasi build` updates the copy",
            artifact.display()
        );
    }
}

/// The part of an artifact's path below the `target/` of the project or of its workspace, or `None` for
/// one that isn't there, which something else than Cargo puts in its place.
fn within_target_dir<'a>(project_dir: &Path, artifact: &'a Path) -> Option<&'a Path> {
    let mut path = artifact.strip_prefix(project_dir).ok()?;
    while let Ok(rest) = path.strip_prefix("..") {
        path = rest;
    }

    // Cargo puts nothing right into its target directory.
    path.strip_prefix("target")
        .ok()
        .filter(|path| path.components().count() > 1)
}

/// The file at `path` in Cargo's target directory, wherever that is, if Cargo's `messages` say that this
/// build made it. One that's only there can be from an earlier build, or from another project.
fn made_by_cargo(messages: impl BufRead, path: &Path) -> Option<PathBuf> {
    let mut made: Vec<PathBuf> = messages
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_slice::<serde_json::Value>(&line).ok())
        .flat_map(|message| message["filenames"].as_array().cloned().unwrap_or_default())
        .filter_map(|file| file.as_str().map(PathBuf::from))
        .filter(|file| file.ends_with(path))
        .collect();
    made.dedup();
    // It can be configured to build for several platforms at once. Then none of the files is the one at `path`...
    made.pop().filter(|_| made.is_empty())
}

pub fn parse_target(value: &str) -> Result<TargetKind, String> {
    match value {
        "wasi" => Ok(TargetKind::Wasi),
        "workers" => Ok(TargetKind::Workers),
        "native" => Ok(TargetKind::Native),
        other => Err(format!(
            "unknown target `{other}`; expected `wasi`, `workers`, or `native`"
        )),
    }
}

pub fn parse_profile(value: &str) -> Result<BuildProfile, String> {
    match value {
        "dev" | "debug" => Ok(BuildProfile::Dev),
        "release" => Ok(BuildProfile::Release),
        other => Err(format!(
            "unknown profile `{other}`; expected `dev` or `release`"
        )),
    }
}

fn append_rustflag(existing: Option<&str>, flag: &str) -> String {
    match existing {
        Some(prev) if prev.contains(flag) => prev.to_owned(),
        Some(prev) if !prev.trim().is_empty() => format!("{prev} {flag}"),
        _ => flag.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::{
        append_rustflag, collect_artifact, made_by_cargo, parse_profile, parse_target,
        within_target_dir,
    };
    use laravel_wasi_manifest::{BuildProfile, TargetKind};

    #[test]
    fn what_cargo_builds_elsewhere_is_copied_to_where_the_manifest_has_it() {
        let dir = std::env::temp_dir().join(format!("laravel-wasi-target-{}", std::process::id()));
        let path = "wasm32-wasip2/release/app.wasm";
        let artifact = dir.join("app/target").join(path);
        let build = |target_dir: &str, contents: &str| {
            let built = dir.join("app").join(target_dir).join(path);
            fs::create_dir_all(built.parent().unwrap()).unwrap();
            fs::write(&built, contents).unwrap();
            collect_artifact(&built, &artifact).unwrap();
            fs::read_to_string(&artifact).unwrap()
        };

        fs::create_dir_all(dir.join("app")).unwrap();
        assert_eq!(build("../shared", "first"), "first");
        assert_eq!(build("../shared", "second"), "second");
        assert_eq!(build("target", "in place"), "in place");
        assert_eq!(build("../app/target", "in place"), "in place");

        // Two builds at once: whichever ends last, the file is whole.
        let contents = ["a".repeat(1 << 20), "b".repeat(1 << 21)];
        std::thread::scope(|scope| {
            for (index, contents) in contents.iter().enumerate() {
                let built = dir.join(format!("built-{index}"));
                fs::write(&built, contents).unwrap();
                let artifact = &artifact;
                scope.spawn(move || {
                    for _ in 0..20 {
                        collect_artifact(&built, artifact).unwrap();
                    }
                });
            }
        });
        assert!(contents.contains(&fs::read_to_string(&artifact).unwrap()));

        // One that can't be put in place leaves nothing behind either.
        fs::create_dir_all(artifact.with_file_name("taken/by-a-directory")).unwrap();
        let taken = artifact.with_file_name("taken");
        assert!(collect_artifact(&dir.join("built-0"), &taken).is_err());
        let mut left: Vec<_> = fs::read_dir(artifact.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["app.wasm", "app.wasm.copied-from", "taken"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_paths_in_a_target_directory_are_cargos() {
        let project = Path::new("/home/target/app");
        for (component, within) in [
            ("target/release/app.wasm", Some("release/app.wasm")),
            ("../../target/release/app.wasm", Some("release/app.wasm")),
            ("target/app.wasm", None),
            ("dist/app.wasm", None),
            ("dist/target/app.wasm", None),
            ("/srv/target/app.wasm", None),
        ] {
            assert_eq!(
                within_target_dir(project, &project.join(component)),
                within.map(Path::new),
                "{component}"
            );
        }
    }

    #[test]
    fn a_build_made_the_one_file_that_cargo_lists_for_the_path() {
        let path = Path::new("release/app");
        for (files, made) in [
            (
                &["/t/release/app", "/t/release/app"][..],
                Some("/t/release/app"),
            ),
            (
                &["/t/release/build-script", "/t/linux/release/app"],
                Some("/t/linux/release/app"),
            ),
            (&["/t/linux/release/app", "/t/darwin/release/app"], None),
            (&["/t/debug/app", "/t/release/my-app"], None),
        ] {
            let messages: String = files
                .iter()
                .map(|file| format!("{{\"filenames\":[\"{file}\"]}}\nnot a message\n"))
                .collect();
            assert_eq!(
                made_by_cargo(messages.as_bytes(), path).as_deref(),
                made.map(Path::new),
                "{files:?}"
            );
        }
    }

    #[test]
    fn a_dry_run_quotes_what_a_shell_would_change() {
        for (text, quoted) in [
            ("--release", "--release"),
            ("app/extra,own", "app/extra,own"),
            ("", "''"),
            ("make component", "'make component'"),
            ("/a/$b", "'/a/$b'"),
            ("it's", r"'it'\''s'"),
        ] {
            assert_eq!(super::shell_quoted(text), quoted);
        }
    }

    #[test]
    fn parses_targets_and_profiles() {
        assert_eq!(parse_target("wasi").unwrap(), TargetKind::Wasi);
        assert_eq!(parse_target("workers").unwrap(), TargetKind::Workers);
        assert_eq!(parse_target("native").unwrap(), TargetKind::Native);
        assert!(parse_target("unknown").is_err());

        assert_eq!(parse_profile("dev").unwrap(), BuildProfile::Dev);
        assert_eq!(parse_profile("release").unwrap(), BuildProfile::Release);
        assert!(parse_profile("fast").is_err());
    }

    #[test]
    fn appends_rustflags_without_duplicating() {
        assert_eq!(
            append_rustflag(None, "--cfg tokio_unstable"),
            "--cfg tokio_unstable"
        );
        assert_eq!(
            append_rustflag(Some("-C opt-level=2"), "--cfg tokio_unstable"),
            "-C opt-level=2 --cfg tokio_unstable"
        );
        assert_eq!(
            append_rustflag(Some("--cfg tokio_unstable"), "--cfg tokio_unstable"),
            "--cfg tokio_unstable"
        );
    }
}
