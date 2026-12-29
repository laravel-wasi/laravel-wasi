//! Deployment packagers (`laravel-wasi package <target>`).
//!
//! Generates target-specific deployment artifacts directly from `laravel.toml`:
//! - `spin`    — Fermyon Spin v2 `spin.toml`
//! - `workers` — Cloudflare Workers `wrangler.toml` (+ D1 `migrations/` directory)
//! - `oci`     — OCI/Docker `Dockerfile` + `.dockerignore`
//! - `ec2`     — Linux systemd unit (`<app>.service`) + `<app>.env.example`
//! - `lambda`  — AWS Lambda container (`Dockerfile` with Lambda Web Adapter + SAM `template.yaml`)
//! - `azure`   — Azure Functions Custom Handler (`host.json` + `http/function.json`)
//! - `gcp`     — Google Cloud Run `Dockerfile` + Knative `service.yaml`
//! - `wasmer`  — Wasmer / Wasmer Edge WCGI (`wasmer.toml` + `app.yaml`)
//! - `wasip3`  — WASI Preview 3 (`wasi:http/handler@0.3`) bundle (`laravel.toml` + `spin.toml`)

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use laravel_wasi_manifest::{
    AllowedHost, DatabaseDriver, DiskDriver, Manifest, QueueDriver, VariableSpec,
};

use crate::build::{check_worker, warn_if_outdated, workers_dir};
use crate::find_manifest;

const USAGE: &str = "\
Usage: laravel-wasi package <target> [options]

Targets:
  spin      Generate a Fermyon Spin v2 manifest (spin.toml)
  workers   Generate a Cloudflare Workers config (wrangler.toml + D1 migrations/)
  oci       Generate a container image definition (Dockerfile + .dockerignore)
  ec2       Generate a systemd service unit (<app>.service) + env template
  lambda    Generate an AWS Lambda Web Adapter container (Dockerfile + SAM template.yaml)
  azure     Generate an Azure Functions custom handler (host.json + http/function.json)
  gcp       Generate a Google Cloud Run container + Knative service.yaml
  wasmer    Generate a Wasmer / Wasmer Edge WCGI package (wasmer.toml + app.yaml)
  wasip3    Generate a WASI Preview 3 (wasi:http/handler@0.3) package (laravel.toml + spin.toml)

Options:
  --manifest <path>         Path to laravel.toml (defaults to ./laravel.toml)
  --out <dir>               Output directory (defaults to <project>/dist/<target>)
  --component <path>        Override the .wasm component path written into manifests
  --force                   Overwrite existing generated files
  --allow-ephemeral-sqlite  Allow packaging SQLite databases for AWS Lambda (ephemeral /tmp storage; dev/testing only)
  -h, --help                Show this help";

/// Supported deployment packaging targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageTarget {
    /// Fermyon Spin v2 (`spin.toml`).
    Spin,
    /// Cloudflare Workers (`wrangler.toml` + D1 migrations).
    Workers,
    /// OCI / Docker container (`Dockerfile` + `.dockerignore`).
    Oci,
    /// AWS EC2 / Linux systemd unit (`<app>.service` + `<app>.env.example`).
    Ec2,
    /// AWS Lambda container image with AWS Lambda Web Adapter (`Dockerfile` + SAM `template.yaml`).
    Lambda,
    /// Azure Functions custom handler (`host.json` + `http/function.json`).
    Azure,
    /// Google Cloud Run (`Dockerfile` + `service.yaml`).
    Gcp,
    /// Wasmer / Wasmer Edge WCGI (`wasmer.toml` + `app.yaml`).
    Wasmer,
    /// WASI Preview 3 (`wasi:http/handler@0.3`) bundle (`laravel.toml` + `spin.toml`).
    Wasip3,
}

impl PackageTarget {
    /// Parses a target name from CLI arguments.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "spin" => Ok(Self::Spin),
            "workers" | "cloudflare" | "cf" => Ok(Self::Workers),
            "oci" | "docker" | "container" => Ok(Self::Oci),
            "ec2" | "systemd" => Ok(Self::Ec2),
            "lambda" | "aws-lambda" => Ok(Self::Lambda),
            "azure" | "azure-functions" => Ok(Self::Azure),
            "gcp" | "cloud-run" | "cloudrun" => Ok(Self::Gcp),
            "wasmer" | "wasmer-edge" | "wcgi" => Ok(Self::Wasmer),
            "wasip3" | "p3" | "spin-p3" => Ok(Self::Wasip3),
            other => Err(format!(
                "unknown package target `{other}`; expected one of: spin, workers, oci, ec2, lambda, azure, gcp, wasmer, wasip3"
            )),
        }
    }

    /// Canonical directory slug for this target.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Spin => "spin",
            Self::Workers => "workers",
            Self::Oci => "oci",
            Self::Ec2 => "ec2",
            Self::Lambda => "lambda",
            Self::Azure => "azure",
            Self::Gcp => "gcp",
            Self::Wasmer => "wasmer",
            Self::Wasip3 => "wasip3",
        }
    }
}

/// Options for [`package_manifest`].
#[derive(Clone, Debug)]
pub struct PackageOptions {
    /// Target platform to package for.
    pub target: PackageTarget,
    /// Optional explicit path to `laravel.toml`.
    pub manifest: Option<PathBuf>,
    /// Optional output directory (defaults to `<project>/dist/<target>`).
    pub out_dir: Option<PathBuf>,
    /// Optional override for the `.wasm` component path.
    pub component_override: Option<String>,
    /// Overwrite existing files if present.
    pub force: bool,
    /// Explicitly allow ephemeral `/tmp` SQLite databases when packaging for AWS Lambda.
    pub allow_ephemeral_sqlite: bool,
}

/// CLI entry point for `laravel-wasi package`.
pub fn run(args: &[String]) -> Result<(), String> {
    let Some(opts) = parse_args(args)? else {
        println!("{USAGE}");
        return Ok(());
    };
    let written = package_manifest(&opts)?;
    println!(
        "Packaged {} artifact(s) for `{}`:",
        written.len(),
        opts.target.slug()
    );
    for path in &written {
        println!("  {}", path.display());
    }
    Ok(())
}

fn parse_args(args: &[String]) -> Result<Option<PackageOptions>, String> {
    if args.is_empty() {
        return Ok(None);
    }
    let mut target: Option<PackageTarget> = None;
    let mut manifest: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut component_override: Option<String> = None;
    let mut force = false;
    let mut allow_ephemeral_sqlite = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(None),
            "--manifest" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "`--manifest` requires a file path".to_owned())?;
                manifest = Some(PathBuf::from(value));
            }
            "--out" | "-o" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "`--out` requires a directory path".to_owned())?;
                out_dir = Some(PathBuf::from(value));
            }
            "--component" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "`--component` requires a path".to_owned())?;
                component_override = Some(value.clone());
            }
            "--force" => force = true,
            "--allow-ephemeral-sqlite" => allow_ephemeral_sqlite = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option `{flag}` for `package`\n\n{USAGE}"));
            }
            positional => {
                if target.is_some() {
                    return Err(format!(
                        "unexpected extra argument `{positional}`\n\n{USAGE}"
                    ));
                }
                target = Some(PackageTarget::parse(positional)?);
            }
        }
        i += 1;
    }

    let target = target.ok_or_else(|| format!("missing target for `package`\n\n{USAGE}"))?;
    Ok(Some(PackageOptions {
        target,
        manifest,
        out_dir,
        component_override,
        force,
        allow_ephemeral_sqlite,
    }))
}

/// Generates deployment artifacts for `opts.target` and returns the list of written file paths.
pub fn package_manifest(opts: &PackageOptions) -> Result<Vec<PathBuf>, String> {
    let manifest_path = find_manifest(opts.manifest.as_deref())?;
    let project_dir = manifest_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read `{}`: {e}", manifest_path.display()))?;
    let manifest = Manifest::from_toml_str(&raw).map_err(|e| e.to_string())?;

    let mut sqlite_dbs: Vec<&str> = manifest
        .database
        .iter()
        .filter(|(_, spec)| spec.driver == DatabaseDriver::Sqlite)
        .map(|(name, _)| name.as_str())
        .collect();
    sqlite_dbs.sort_unstable();
    // These may keep the file, on a volume or a machine of their own, so they aren't refused.
    if !sqlite_dbs.is_empty()
        && matches!(
            opts.target,
            PackageTarget::Oci | PackageTarget::Gcp | PackageTarget::Azure
        )
    {
        eprintln!(
            "warning: `{}` keeps SQLite database connection(s) [{}] in a file beside `laravel.toml`. \
             Unless that is on a writable volume, each instance starts with an empty database of its own, without its tables, \
             and logins fail. Where it can't be written, as in an Azure Functions package, the host doesn't start. Configure a database that every instance reaches, such as PostgreSQL.",
            manifest.app.name,
            sqlite_dbs.join(", ")
        );
    }
    if opts.target == PackageTarget::Lambda && !sqlite_dbs.is_empty() {
        if !opts.allow_ephemeral_sqlite {
            return Err(format!(
                "refusing to package `{}` for AWS Lambda with SQLite database connection(s) [{}]: \
                     AWS Lambda mounts `/app` read-only and `/tmp` is private and ephemeral per execution environment, \
                     so migrations and writes will not survive instance replacement. \
                     Configure a durable database (e.g. `driver = \"postgres\"` with RDS/Aurora/Neon) \
                     or re-run with `--allow-ephemeral-sqlite` for development/testing.",
                manifest.app.name,
                sqlite_dbs.join(", ")
            ));
        }
        eprintln!(
            "warning: packaging `{}` for AWS Lambda with ephemeral SQLite connection(s) [{}] under `/tmp/.laravel`; \
                 migrations and writes will not survive Lambda execution-environment replacement.",
            manifest.app.name,
            sqlite_dbs.join(", ")
        );
    }

    // The packaged `wrangler.toml` runs `worker-build`, even in a project with a `build.command`.
    if opts.target == PackageTarget::Workers {
        check_worker(&project_dir)?;
    }

    let out_dir = opts
        .out_dir
        .clone()
        .unwrap_or_else(|| project_dir.join("dist").join(opts.target.slug()));
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("failed to create `{}`: {e}", out_dir.display()))?;

    let component = opts
        .component_override
        .clone()
        .or_else(|| manifest.app.component.clone())
        .unwrap_or_else(|| format!("target/wasm32-wasip2/release/{}.wasm", manifest.app.name));
    // The other targets don't take this component.
    if matches!(
        opts.target,
        PackageTarget::Spin
            | PackageTarget::Oci
            | PackageTarget::Ec2
            | PackageTarget::Lambda
            | PackageTarget::Gcp
    ) {
        warn_if_outdated(&project_dir.join(&component));
    }

    let mut written = Vec::new();
    match opts.target {
        PackageTarget::Spin => {
            let spin_component = if opts.component_override.is_some() {
                component.clone()
            } else {
                path_relative_to_out(&project_dir, &out_dir, &component)
            };
            let content = render_spin_toml(&manifest, &spin_component);
            written.push(write_file(
                &out_dir.join("spin.toml"),
                &content,
                opts.force,
            )?);
        }
        PackageTarget::Workers => {
            let workers_root = workers_dir(&project_dir);
            let main_rel = relative_dir(&out_dir, &workers_root);
            let build_cwd = (workers_root != project_dir).then_some("workers");
            let public = project_dir.join("public");
            let assets = public
                .is_dir()
                .then(|| relative_dir(&out_dir, &public))
                .flatten();
            let databases = d1_databases(&manifest, &workers_root, &out_dir)?;
            for database in databases.iter().filter(|database| database.guessed) {
                eprintln!(
                    "warning: `wrangler deploy` will use the D1 database `{}`, and create it if there is none. \
                     If the application has another one already, set its ID as `d1_database_id` in `laravel.toml`, under `[deploy.cloudflare]`.",
                    database.name.as_deref().unwrap_or_default()
                );
            }
            let content = render_wrangler_toml(
                &manifest,
                &databases,
                main_rel.as_deref(),
                build_cwd,
                assets.as_deref(),
            );
            written.push(write_file(
                &out_dir.join("wrangler.toml"),
                &content,
                opts.force,
            )?);
            if databases
                .iter()
                .any(|database| database.migrations_dir.is_none())
            {
                let mig_out = out_dir.join("migrations");
                fs::create_dir_all(&mig_out)
                    .map_err(|e| format!("failed to create `{}`: {e}", mig_out.display()))?;
                let mig_candidates = [
                    workers_root.join("migrations"),
                    project_dir.join("database").join("migrations"),
                ];
                let mut copied = 0usize;
                for src_mig in mig_candidates {
                    if !src_mig.is_dir() || src_mig == mig_out {
                        continue;
                    }
                    let mut entries: Vec<PathBuf> = fs::read_dir(&src_mig)
                        .map_err(|e| format!("failed to read `{}`: {e}", src_mig.display()))?
                        .filter_map(|e| e.ok().map(|de| de.path()))
                        .filter(|p| p.extension().is_some_and(|ext| ext == "sql"))
                        .collect();
                    entries.sort();
                    for sql in entries {
                        if let Some(name) = sql.file_name() {
                            let body = fs::read_to_string(&sql)
                                .map_err(|e| format!("failed to read `{}`: {e}", sql.display()))?;
                            written.push(write_file(&mig_out.join(name), &body, opts.force)?);
                            copied += 1;
                        }
                    }
                    if copied > 0 {
                        break;
                    }
                }
                if copied == 0 {
                    written.push(write_file(
                        &mig_out.join("0001_init.sql"),
                        "-- Add Cloudflare D1 SQL migrations here (applied via `wrangler d1 migrations apply`).\n",
                        opts.force,
                    )?);
                }
            }
        }
        PackageTarget::Oci => {
            let dockerfile = render_oci_dockerfile(&manifest, &component, false);
            let dockerignore = render_dockerignore();
            written.push(write_file(
                &out_dir.join("Dockerfile"),
                &dockerfile,
                opts.force,
            )?);
            written.push(write_file(
                &out_dir.join(".dockerignore"),
                &dockerignore,
                opts.force,
            )?);
        }
        PackageTarget::Ec2 => {
            let explicit_component =
                if opts.component_override.is_some() || manifest.app.component.is_none() {
                    Some(component.as_str())
                } else {
                    None
                };
            let service = render_systemd_unit(&manifest, explicit_component);
            let env_example = render_env_example(&manifest);
            written.push(write_file(
                &out_dir.join(format!("{}.service", manifest.app.name)),
                &service,
                opts.force,
            )?);
            written.push(write_file(
                &out_dir.join(format!("{}.env.example", manifest.app.name)),
                &env_example,
                opts.force,
            )?);
        }
        PackageTarget::Lambda => {
            let dockerfile = render_lambda_dockerfile(&manifest, &component);
            let dockerignore = render_dockerignore();
            let docker_context =
                relative_dir(&out_dir, &project_dir).unwrap_or_else(|| ".".to_owned());
            let dockerfile_rel = relative_dir(&project_dir, &out_dir)
                .map(|dir| format!("{dir}/Dockerfile"))
                .unwrap_or_else(|| "Dockerfile".to_owned());
            let template_yaml =
                render_lambda_sam_template(&manifest, &docker_context, &dockerfile_rel);
            written.push(write_file(
                &out_dir.join("Dockerfile"),
                &dockerfile,
                opts.force,
            )?);
            written.push(write_file(
                &out_dir.join(".dockerignore"),
                &dockerignore,
                opts.force,
            )?);
            written.push(write_file(
                &out_dir.join("template.yaml"),
                &template_yaml,
                opts.force,
            )?);
        }
        PackageTarget::Azure => {
            let host_json = render_azure_host_json(&manifest);
            let func_json = render_azure_function_json();
            written.push(write_file(
                &out_dir.join("host.json"),
                &host_json,
                opts.force,
            )?);
            let http_dir = out_dir.join("http");
            fs::create_dir_all(&http_dir)
                .map_err(|e| format!("failed to create `{}`: {e}", http_dir.display()))?;
            written.push(write_file(
                &http_dir.join("function.json"),
                &func_json,
                opts.force,
            )?);
        }
        PackageTarget::Gcp => {
            let dockerfile = render_oci_dockerfile(&manifest, &component, true);
            let service_yaml = render_gcp_service_yaml(&manifest);
            written.push(write_file(
                &out_dir.join("Dockerfile"),
                &dockerfile,
                opts.force,
            )?);
            written.push(write_file(
                &out_dir.join("service.yaml"),
                &service_yaml,
                opts.force,
            )?);
        }
        PackageTarget::Wasmer => {
            let has_wasmer_subdir = project_dir.join("wasmer").join("Cargo.toml").is_file();
            let wasmer_component = if let Some(override_path) = opts.component_override.as_deref() {
                override_path.to_owned()
            } else {
                let default_rel = if has_wasmer_subdir {
                    format!(
                        "wasmer/target/wasm32-wasip1/release/{}-wasmer.wasm",
                        manifest.app.name
                    )
                } else {
                    format!("target/wasm32-wasip1/release/{}.wasm", manifest.app.name)
                };
                path_relative_to_out(&project_dir, &out_dir, &default_rel)
            };
            let wasmer_toml = render_wasmer_toml(&manifest, &wasmer_component, has_wasmer_subdir);
            let app_yaml = render_wasmer_app_yaml(&manifest);
            written.push(write_file(
                &out_dir.join("wasmer.toml"),
                &wasmer_toml,
                opts.force,
            )?);
            written.push(write_file(
                &out_dir.join("app.yaml"),
                &app_yaml,
                opts.force,
            )?);
        }
        PackageTarget::Wasip3 => {
            let has_wasip3_subdir = project_dir.join("wasip3").join("Cargo.toml").is_file();
            let crate_slug = manifest.app.name.replace('-', "_");
            let p3_component = if let Some(override_path) = opts.component_override.as_deref() {
                override_path.to_owned()
            } else {
                let default_rel = if has_wasip3_subdir {
                    format!("wasip3/target/wasm32-wasip2/release/{crate_slug}_wasip3.wasm")
                } else {
                    format!("target/wasm32-wasip2/release/{crate_slug}.wasm")
                };
                path_relative_to_out(&project_dir, &out_dir, &default_rel)
            };
            let host_toml = render_wasip3_host_toml(
                &manifest,
                &p3_component,
                &project_dir,
                &out_dir,
                has_wasip3_subdir,
            );
            let spin_toml = render_spin_toml(&manifest, &p3_component);
            written.push(write_file(
                &out_dir.join("laravel.toml"),
                &host_toml,
                opts.force,
            )?);
            written.push(write_file(
                &out_dir.join("spin.toml"),
                &spin_toml,
                opts.force,
            )?);
        }
    }

    Ok(written)
}

fn write_file(path: &Path, content: &str, force: bool) -> Result<PathBuf, String> {
    if path.exists() && !force {
        return Err(format!(
            "refusing to overwrite existing `{}`; pass `--force` to overwrite",
            path.display()
        ));
    }
    fs::write(path, content).map_err(|e| format!("failed to write `{}`: {e}", path.display()))?;
    Ok(path.to_path_buf())
}

fn canonical_or_abs(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    normalized(&abs)
}

/// An absolute path without its `.` and `..`, whether or not it exists here.
fn normalized(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn diff_paths(from_dir: &Path, target: &Path) -> PathBuf {
    let from = canonical_or_abs(from_dir);
    let to = canonical_or_abs(target);
    let from_comps: Vec<_> = from.components().collect();
    let to_comps: Vec<_> = to.components().collect();
    let common = from_comps
        .iter()
        .zip(&to_comps)
        .take_while(|(a, b)| a == b)
        .count();
    let mut rel = PathBuf::new();
    for _ in common..from_comps.len() {
        rel.push("..");
    }
    for comp in &to_comps[common..] {
        rel.push(comp.as_os_str());
    }
    rel
}

fn path_relative_to_out(project_dir: &Path, out_dir: &Path, component: &str) -> String {
    let comp_path = Path::new(component);
    if comp_path.is_absolute() {
        return component.to_owned();
    }
    let target = project_dir.join(comp_path);
    let rel = diff_paths(out_dir, &target);
    rel.to_string_lossy().replace('\\', "/")
}

fn relative_dir(out_dir: &Path, project_dir: &Path) -> Option<String> {
    let rel = diff_paths(out_dir, project_dir);
    let s = rel.to_string_lossy().replace('\\', "/");
    if s.is_empty() || s == "." {
        None
    } else {
        Some(s)
    }
}

fn spin_outbound_host(entry: &str) -> String {
    let Ok(parsed) = AllowedHost::parse(entry) else {
        return entry.to_owned();
    };
    if matches!(parsed.scheme.as_str(), "http" | "https" | "udp") {
        if let Some((_, rest)) = entry.split_once("://") {
            return format!("{}://{rest}", parsed.scheme);
        }
        return entry.to_owned();
    }
    let host = if parsed.host.contains(':') {
        format!("[{}]", parsed.host)
    } else {
        parsed.host
    };
    format!("tcp://{host}:{}", parsed.port)
}

fn systemd_quote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(crate) fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_string(s: &str) -> String {
    toml_string(s)
}

fn component_id(app_name: &str) -> String {
    let mut id = String::with_capacity(app_name.len());
    for ch in app_name.chars() {
        if ch.is_ascii_alphanumeric() {
            id.push(ch.to_ascii_lowercase());
        } else {
            id.push('-');
        }
    }
    let trimmed = id.trim_matches('-');
    if trimmed.is_empty() {
        "app".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// The name of the application's Worker. It's part of its `workers.dev` address, so it takes no
/// underscores or uppercase letters, no dash at either end, and at most 63 characters.
pub(crate) fn worker_name(app_name: &str) -> String {
    let mut name = component_id(app_name);
    name.truncate(63);
    name.truncate(name.trim_end_matches('-').len());
    name
}

fn binding_ident(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "DEFAULT".to_owned()
    } else {
        out
    }
}

fn split_variables(manifest: &Manifest) -> (Vec<(String, String)>, Vec<String>) {
    let mut plain = Vec::new();
    let mut secrets = Vec::new();
    for (key, spec) in &manifest.variables {
        match spec {
            VariableSpec::Literal(val) => plain.push((key.clone(), val.clone())),
            VariableSpec::Detailed(binding) => {
                if binding.secret {
                    secrets.push(key.clone());
                } else if let Some(default) = &binding.default {
                    plain.push((key.clone(), default.clone()));
                } else {
                    secrets.push(key.clone());
                }
            }
        }
    }
    (plain, secrets)
}

/// Names the header a host reports the client's address in.
const CLIENT_ADDR_VARIABLE: &str = "LARAVEL_CLIENT_ADDR_HEADER";

/// Renders a Fermyon Spin v2 `spin.toml`.
#[must_use]
pub fn render_spin_toml(manifest: &Manifest, component_source: &str) -> String {
    let comp = component_id(&manifest.app.name);
    let route = manifest
        .deploy
        .spin
        .as_ref()
        .and_then(|s| s.route.as_deref())
        .unwrap_or("/...");

    let mut out = String::new();
    let _ = writeln!(out, "spin_manifest_version = 2\n");
    let _ = writeln!(out, "[application]");
    let _ = writeln!(out, "name = {}", toml_string(&manifest.app.name));
    let _ = writeln!(out, "version = \"0.1.0\"");
    let _ = writeln!(
        out,
        "description = {}\n",
        toml_string(&format!("{} (packaged by laravel-wasi)", manifest.app.name))
    );

    let _ = writeln!(out, "[[trigger.http]]");
    let _ = writeln!(out, "route = {}", toml_string(route));
    let _ = writeln!(out, "component = {}\n", toml_string(&comp));

    let _ = writeln!(out, "[component.{comp}]");
    let _ = writeln!(out, "source = {}", toml_string(component_source));

    let sqlite_dbs: Vec<String> = manifest
        .database
        .iter()
        .filter(|(_, db)| db.driver == DatabaseDriver::Sqlite)
        .map(|(name, _)| toml_string(name))
        .collect();
    if !sqlite_dbs.is_empty() {
        let _ = writeln!(out, "sqlite_databases = [{}]", sqlite_dbs.join(", "));
    }

    let kv_stores: Vec<String> = manifest.kv.keys().map(|k| toml_string(k)).collect();
    if !kv_stores.is_empty() {
        let _ = writeln!(out, "key_value_stores = [{}]", kv_stores.join(", "));
    }

    if !manifest.outbound.allowed_hosts.is_empty() {
        let hosts: Vec<String> = manifest
            .outbound
            .allowed_hosts
            .iter()
            .map(|h| toml_string(&spin_outbound_host(h)))
            .collect();
        let _ = writeln!(out, "allowed_outbound_hosts = [{}]", hosts.join(", "));
    }

    let (plain, secrets) = split_variables(manifest);
    let _ = writeln!(out, "\n[component.{comp}.environment]");
    // The only header Spin writes the client's address in: clients could set any other themselves.
    let _ = writeln!(out, "{CLIENT_ADDR_VARIABLE} = \"spin-client-addr\"");
    for (k, v) in plain.iter().filter(|(k, _)| k != CLIENT_ADDR_VARIABLE) {
        let _ = writeln!(out, "{k} = {}", toml_string(v));
    }
    for key in secrets.iter().filter(|key| *key != CLIENT_ADDR_VARIABLE) {
        let _ = writeln!(
            out,
            "# {key} = \"<set via Spin runtime variables / secret store>\""
        );
    }

    out
}

/// A D1 database that a packaged Worker binds.
#[derive(Debug)]
pub struct D1Database {
    binding: String,
    /// Left out where the Worker's own binding has none: Wrangler then keeps the one it's deployed with.
    name: Option<String>,
    id: Option<String>,
    /// The other settings of the Worker's own binding, such as `migrations_table` and `jurisdiction`.
    settings: toml::Table,
    /// Its own directory of SQL files, relative to the package. Without one, they are in `migrations`,
    /// which the package has a copy of.
    migrations_dir: Option<String>,
    /// Neither `laravel.toml` nor the Worker's own configuration says which one it is.
    guessed: bool,
}

/// The D1 databases of `manifest`. One that the Worker's own `wrangler.toml` binds is the same database
/// here: under another name, a deployment would replace it with a new and empty one.
fn d1_databases(
    manifest: &Manifest,
    workers_root: &Path,
    out_dir: &Path,
) -> Result<Vec<D1Database>, String> {
    let wrangler_toml = workers_root.join("wrangler.toml");
    let config: toml::Table = if wrangler_toml.exists() {
        fs::read_to_string(&wrangler_toml)
            .map_err(|e| e.to_string())
            .and_then(|text| text.parse().map_err(|e: toml::de::Error| e.to_string()))
            .map_err(|e| format!("failed to read `{}`: {e}", wrangler_toml.display()))?
    } else {
        toml::Table::new()
    };
    let bound = config.get("d1_databases").and_then(toml::Value::as_array);
    let configured_id = manifest
        .deploy
        .cloudflare
        .as_ref()
        .and_then(|cloudflare| cloudflare.d1_database_id.clone());
    let json = ["wrangler.json", "wrangler.jsonc"]
        .map(|name| workers_root.join(name))
        .into_iter()
        .find(|path| path.exists());
    let databases: Vec<_> = manifest
        .database
        .iter()
        .filter(|(_, db)| matches!(db.driver, DatabaseDriver::D1 | DatabaseDriver::Sqlite))
        .map(|(name, _)| {
            let binding = if name == "default" {
                "DB".to_owned()
            } else {
                binding_ident(name)
            };
            let known = bound.into_iter().flatten().find(|database| {
                database.get("binding").and_then(toml::Value::as_str) == Some(&binding)
            });
            let mut settings = known
                .and_then(toml::Value::as_table)
                .cloned()
                .unwrap_or_default();
            // These are written by themselves.
            for key in ["binding", "database_name", "database_id", "migrations_dir"] {
                settings.remove(key);
            }
            let bound_already = known.is_some();
            let known = |key: &str| Some(known?.get(key)?.as_str()?.to_owned());
            let own_dir = known("migrations_dir").unwrap_or_else(|| "migrations".to_owned());
            let own_dir = own_dir.trim_start_matches("./").trim_end_matches('/');
            let pattern = known("migrations_pattern");
            let migrations_dir = (own_dir != "migrations" || pattern.is_some())
                .then(|| relative_dir(out_dir, &workers_root.join(own_dir)))
                .flatten();
            // Wrangler takes a pattern only in that directory.
            if let (Some(pattern), Some(directory)) = (pattern, &migrations_dir)
                && let Some(files) = pattern
                    .trim_start_matches("./")
                    .strip_prefix(own_dir)
                    .and_then(|files| files.strip_prefix('/'))
            {
                let pattern = format!("{directory}/{files}");
                settings.insert("migrations_pattern".to_owned(), pattern.into());
            }
            let id = configured_id.clone().or_else(|| known("database_id"));
            D1Database {
                guessed: id.is_none() && !bound_already,
                name: if bound_already {
                    known("database_name")
                } else {
                    Some(format!("{}-{name}", worker_name(&manifest.app.name)))
                },
                binding,
                id,
                settings,
                migrations_dir,
            }
        })
        .collect();
    // Wrangler reads these before `wrangler.toml`, and this doesn't.
    if let (Some(json), true) = (json, databases.iter().any(|database| database.id.is_none())) {
        return Err(format!(
            "`{}` may bind a D1 database, which this command can't read. Set its ID as `d1_database_id` in \
             `laravel.toml`, under `[deploy.cloudflare]`, so that the package doesn't get a new and empty one.",
            json.display()
        ));
    }
    Ok(databases)
}

/// Renders a Cloudflare Workers `wrangler.toml`.
///
/// `main_rel` rebases `main` from the output directory to the Workers crate
/// directory (Wrangler resolves `main` relative to `wrangler.toml`), while
/// `build_cwd` is resolved by Wrangler relative to the caller's working
/// directory (the project root when running `wrangler deploy --config ...`).
/// `assets` is the project's `public` directory, relative like `main`:
/// Cloudflare serves its files, which the Worker doesn't have.
#[must_use]
pub fn render_wrangler_toml(
    manifest: &Manifest,
    databases: &[D1Database],
    main_rel: Option<&str>,
    build_cwd: Option<&str>,
    assets: Option<&str>,
) -> String {
    let cf = manifest.deploy.cloudflare.as_ref();
    let compat_date = cf
        .and_then(|c| c.compatibility_date.as_deref())
        .unwrap_or("2026-01-01");
    let main_path = match main_rel {
        Some(rel) => format!("{rel}/build/worker/shim.mjs"),
        None => "build/worker/shim.mjs".to_owned(),
    };

    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Deploy from the project root: `wrangler deploy --config <this-file>`"
    );
    let name = worker_name(&manifest.app.name);
    let _ = writeln!(out, "name = {}", toml_string(&name));
    let _ = writeln!(out, "main = {}", toml_string(&main_path));
    let _ = writeln!(out, "compatibility_date = {}", toml_string(compat_date));
    let _ = writeln!(out, "\n[build]");
    let _ = writeln!(out, "command = \"worker-build --release\"");
    if let Some(cwd) = build_cwd {
        let _ = writeln!(out, "cwd = {}", toml_string(cwd));
    }
    if let Some(assets) = assets {
        let _ = writeln!(out, "\n[assets]");
        let _ = writeln!(out, "directory = {}", toml_string(assets));
    }

    let (plain, secrets) = split_variables(manifest);
    if !plain.is_empty() || !secrets.is_empty() {
        let _ = writeln!(out, "\n[vars]");
        for (k, v) in &plain {
            let rendered = if k == "DATABASE_URL" {
                v.strip_prefix("wasi-sqlite://")
                    .and_then(|rest| {
                        let name = rest.split(['/', '?', '#']).next().unwrap_or("");
                        manifest
                            .database
                            .get(name)
                            .filter(|db| {
                                matches!(db.driver, DatabaseDriver::D1 | DatabaseDriver::Sqlite)
                            })
                            .map(|_| {
                                if name == "default" {
                                    "d1://DB".to_owned()
                                } else {
                                    format!("d1://{}", binding_ident(name))
                                }
                            })
                    })
                    .unwrap_or_else(|| v.clone())
            } else {
                v.clone()
            };
            let _ = writeln!(out, "{k} = {}", toml_string(&rendered));
        }
        for key in &secrets {
            let _ = writeln!(out, "# Secret: run `wrangler secret put {key}`");
        }
    }

    for database in databases {
        let _ = writeln!(out, "\n[[d1_databases]]");
        let _ = writeln!(out, "binding = {}", toml_string(&database.binding));
        if let Some(name) = &database.name {
            let _ = writeln!(out, "database_name = {}", toml_string(name));
        }
        // Without one, `wrangler deploy` finds the database by its name, or creates it.
        if let Some(id) = &database.id {
            let _ = writeln!(out, "database_id = {}", toml_string(id));
        }
        let migrations_dir = database.migrations_dir.as_deref().unwrap_or("migrations");
        let _ = writeln!(out, "migrations_dir = {}", toml_string(migrations_dir));
        for (key, value) in &database.settings {
            let _ = writeln!(out, "{key} = {value}");
        }
    }

    for name in manifest.kv.keys() {
        let binding = if name == "default" {
            "KV".to_owned()
        } else {
            binding_ident(name)
        };
        let kv_id = cf
            .and_then(|c| c.kv_namespace_id.as_deref())
            .unwrap_or("00000000000000000000000000000000");
        let _ = writeln!(out, "\n[[kv_namespaces]]");
        let _ = writeln!(out, "binding = {}", toml_string(&binding));
        let _ = writeln!(out, "id = {}", toml_string(kv_id));
    }

    for (name, disk) in &manifest.storage.disks {
        if matches!(disk.driver, DiskDriver::R2 | DiskDriver::Blob) {
            let binding = binding_ident(name);
            let bucket = disk
                .bucket
                .as_deref()
                .or_else(|| cf.and_then(|c| c.r2_bucket_name.as_deref()))
                .unwrap_or(name);
            let _ = writeln!(out, "\n[[r2_buckets]]");
            let _ = writeln!(out, "binding = {}", toml_string(&binding));
            let _ = writeln!(out, "bucket_name = {}", toml_string(bucket));
        }
    }

    if let Some(queue) = &manifest.queue
        && queue.driver == QueueDriver::CloudflareQueues
    {
        let queue_name = format!("{}-jobs", manifest.app.name);
        let _ = writeln!(out, "\n[[queues.producers]]");
        let _ = writeln!(out, "binding = \"JOBS\"");
        let _ = writeln!(out, "queue = {}", toml_string(&queue_name));
        let _ = writeln!(out, "\n[[queues.consumers]]");
        let _ = writeln!(out, "queue = {}", toml_string(&queue_name));
        let _ = writeln!(out, "max_batch_size = {}", queue.max_jobs);
    }

    if let Some(schedule) = &manifest.schedule
        && schedule.enabled
        && !schedule.crons.is_empty()
    {
        let crons: Vec<String> = schedule.crons.iter().map(|c| toml_string(c)).collect();
        let _ = writeln!(out, "\n[triggers]");
        let _ = writeln!(out, "crons = [{}]", crons.join(", "));
    }

    out
}

/// Renders a container `Dockerfile` for OCI/Docker or Google Cloud Run.
#[must_use]
pub fn render_oci_dockerfile(manifest: &Manifest, component: &str, cloud_run: bool) -> String {
    let oci = manifest.deploy.oci.as_ref();
    let base_image = oci
        .and_then(|o| o.base_image.as_deref())
        .unwrap_or("debian:bookworm-slim");
    let port = oci.and_then(|o| o.port).unwrap_or(8080);

    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Generated by `laravel-wasi package` for {}",
        manifest.app.name
    );
    let _ = writeln!(out, "FROM {base_image}");
    let _ = writeln!(
        out,
        "RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*"
    );
    let _ = writeln!(out, "WORKDIR /app");
    let _ = writeln!(
        out,
        "COPY laravel-wasi-host /usr/local/bin/laravel-wasi-host"
    );
    let _ = writeln!(out, "COPY laravel.toml /app/laravel.toml");
    let _ = writeln!(out, "COPY {component} /app/app.wasm");
    if let Some(assets) = &manifest.app.assets_dir {
        let _ = writeln!(out, "COPY {assets} /app/{assets}");
    }
    let _ = writeln!(out, "ENV PORT={port}");
    let _ = writeln!(out, "EXPOSE {port}");
    if cloud_run {
        let _ = writeln!(
            out,
            "CMD [\"sh\", \"-c\", \"exec laravel-wasi-host --manifest /app/laravel.toml --listen 0.0.0.0:${{PORT:-{port}}} /app/app.wasm\"]"
        );
    } else {
        let _ = writeln!(
            out,
            "ENTRYPOINT [\"laravel-wasi-host\", \"--manifest\", \"/app/laravel.toml\", \"--listen\", \"0.0.0.0:{port}\", \"/app/app.wasm\"]"
        );
    }
    out
}

fn render_dockerignore() -> String {
    "\
.git
.env
target/debug
dist
node_modules
"
    .to_owned()
}

/// Renders a systemd service unit for EC2 / Linux VM deployment.
///
/// When `component_override` is `None`, the unit omits the positional component
/// argument so `laravel-wasi-host` resolves `app.component` from the deployed
/// `/srv/<app>/laravel.toml` on each restart.
#[must_use]
pub fn render_systemd_unit(manifest: &Manifest, component_override: Option<&str>) -> String {
    let app = &manifest.app.name;
    let port = manifest
        .deploy
        .oci
        .as_ref()
        .and_then(|o| o.port)
        .unwrap_or(8080);
    let mem_max_mb = manifest.limits.max_memory_mb.saturating_mul(2).max(256);
    let exec_start = match component_override {
        Some(component) => {
            let component_arg = if Path::new(component).is_absolute() {
                component.to_owned()
            } else {
                format!("/srv/{app}/{component}")
            };
            format!(
                "/usr/local/bin/laravel-wasi-host --manifest /srv/{app}/laravel.toml --listen 0.0.0.0:{port} {}",
                systemd_quote(&component_arg)
            )
        }
        None => format!(
            "/usr/local/bin/laravel-wasi-host --manifest /srv/{app}/laravel.toml --listen 0.0.0.0:{port}"
        ),
    };

    // The host creates a SQLite file when it starts, and its journal beside it.
    let home = Path::new("/srv").join(app);
    let mut writable = vec![home.join("storage")];
    for database in manifest.database.values() {
        if database.driver != DatabaseDriver::Sqlite {
            continue;
        }
        let mut directory = match &database.path {
            Some(path) => normalized(&home.join(path)),
            None => home.join(".laravel/default"),
        };
        directory.pop();
        // Each has to exist before the service starts, but the host creates what is below it.
        if !writable.iter().any(|above| directory.starts_with(above)) {
            writable.push(directory);
        }
    }
    // Unlike a command, a path takes its `$` as it is.
    let writable: Vec<String> = writable
        .iter()
        .map(|directory| systemd_quote(&directory.display().to_string()).replace("$$", "$"))
        .collect();
    let writable = writable.join(" ");

    format!(
        "\
[Unit]
Description={app} (laravel-wasi-host)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=laravel
Group=laravel
WorkingDirectory=/srv/{app}
EnvironmentFile=/etc/{app}/env
ExecStart={exec_start}
Restart=on-failure
RestartSec=2
MemoryMax={mem_max_mb}M
NoNewPrivileges=true
ProtectSystem=strict
# Create these before the first start, owned by `laravel`.
ReadWritePaths={writable}
PrivateTmp=true

[Install]
WantedBy=multi-user.target
"
    )
}

fn render_env_example(manifest: &Manifest) -> String {
    let (plain, secrets) = split_variables(manifest);
    let mut out = format!(
        "# Environment template for {} (/etc/{}/env)\n",
        manifest.app.name, manifest.app.name
    );
    for (k, v) in plain {
        let _ = writeln!(out, "{k}={v}");
    }
    for key in secrets {
        let _ = writeln!(out, "{key}=");
    }
    out
}

/// Renders Azure Functions `host.json` for a custom handler backed by `laravel-wasi-host`.
#[must_use]
pub fn render_azure_host_json(manifest: &Manifest) -> String {
    let route_prefix = manifest
        .deploy
        .azure
        .as_ref()
        .and_then(|a| a.route_prefix.as_deref())
        .unwrap_or("");
    format!(
        r#"{{
  "version": "2.0",
  "extensions": {{
    "http": {{
      "routePrefix": {}
    }}
  }},
  "customHandler": {{
    "description": {{
      "defaultExecutablePath": "laravel-wasi-host",
      "arguments": [
        "--manifest",
        "laravel.toml",
        "--listen",
        "127.0.0.1:%FUNCTIONS_CUSTOMHANDLER_PORT%"
      ]
    }},
    "enableForwardingHttpRequest": true
  }}
}}
"#,
        json_string(route_prefix)
    )
}

fn render_azure_function_json() -> String {
    r#"{
  "bindings": [
    {
      "authLevel": "anonymous",
      "type": "httpTrigger",
      "direction": "in",
      "name": "req",
      "route": "{*route}",
      "methods": ["get", "post", "put", "patch", "delete", "head", "options"]
    },
    {
      "type": "http",
      "direction": "out",
      "name": "res"
    }
  ]
}
"#
    .to_owned()
}

/// Renders a Google Cloud Run Knative `service.yaml`.
#[must_use]
pub fn render_gcp_service_yaml(manifest: &Manifest) -> String {
    let app = component_id(&manifest.app.name);
    let port = manifest
        .deploy
        .oci
        .as_ref()
        .and_then(|o| o.port)
        .unwrap_or(8080);
    let timeout_secs = (manifest.limits.request_timeout_ms / 1000).clamp(1, 3600);
    let mem_mi = manifest.limits.max_memory_mb.saturating_mul(2).max(256);
    let (plain, secrets) = split_variables(manifest);

    let mut out = String::new();
    let _ = writeln!(out, "apiVersion: serving.knative.dev/v1");
    let _ = writeln!(out, "kind: Service");
    let _ = writeln!(out, "metadata:");
    let _ = writeln!(out, "  name: {app}");
    let _ = writeln!(out, "spec:");
    let _ = writeln!(out, "  template:");
    let _ = writeln!(out, "    spec:");
    let _ = writeln!(out, "      timeoutSeconds: {timeout_secs}");
    let _ = writeln!(out, "      containers:");
    let _ = writeln!(
        out,
        "        - image: REGION-docker.pkg.dev/PROJECT_ID/{app}/{app}:latest"
    );
    let _ = writeln!(out, "          ports:");
    let _ = writeln!(out, "            - containerPort: {port}");
    let _ = writeln!(out, "          resources:");
    let _ = writeln!(out, "            limits:");
    let _ = writeln!(out, "              memory: {mem_mi}Mi");
    if !plain.is_empty() || !secrets.is_empty() {
        let _ = writeln!(out, "          env:");
        for (k, v) in &plain {
            let _ = writeln!(out, "            - name: {k}");
            let _ = writeln!(out, "              value: {}", json_string(v));
        }
        for key in &secrets {
            let _ = writeln!(
                out,
                "            # Secret `{key}`: bind via Secret Manager (`valueFrom.secretKeyRef`)"
            );
        }
    }
    out
}

/// Renders an AWS Lambda container `Dockerfile` using AWS Lambda Web Adapter.
#[must_use]
pub fn render_lambda_dockerfile(manifest: &Manifest, component: &str) -> String {
    let oci = manifest.deploy.oci.as_ref();
    let base_image = oci
        .and_then(|o| o.base_image.as_deref())
        .unwrap_or("debian:bookworm-slim");
    let port = oci.and_then(|o| o.port).unwrap_or(8080);

    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Generated by `laravel-wasi package lambda` for {}",
        manifest.app.name
    );
    let _ = writeln!(out, "FROM {base_image}");
    let _ = writeln!(
        out,
        "RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*"
    );
    let _ = writeln!(
        out,
        "COPY --from=public.ecr.aws/awsguru/aws-lambda-adapter:0.9.1 /lambda-adapter /opt/extensions/lambda-adapter"
    );
    let _ = writeln!(out, "WORKDIR /app");
    let _ = writeln!(
        out,
        "COPY laravel-wasi-host /usr/local/bin/laravel-wasi-host"
    );
    let _ = writeln!(out, "COPY laravel.toml /app/laravel.toml");
    let _ = writeln!(out, "COPY {component} /app/app.wasm");
    if let Some(assets) = &manifest.app.assets_dir {
        let _ = writeln!(out, "COPY {assets} /app/{assets}");
    }
    // AWS Lambda mounts `/app` read-only and `/tmp` read-write; symlink `.laravel` so default
    // manifest-relative SQLite/KV/storage paths resolve inside `/tmp/.laravel`.
    let _ = writeln!(out, "RUN ln -s /tmp/.laravel /app/.laravel");
    let _ = writeln!(out, "ENV PORT={port}");
    let _ = writeln!(out, "ENV AWS_LWA_READINESS_CHECK_PATH=/up");
    let _ = writeln!(out, "EXPOSE {port}");
    let _ = writeln!(
        out,
        "ENTRYPOINT [\"sh\", \"-c\", \"mkdir -p /tmp/.laravel && exec laravel-wasi-host --manifest /app/laravel.toml --listen 0.0.0.0:${{AWS_LWA_PORT:-${{PORT:-{port}}}}} /app/app.wasm\"]"
    );
    out
}

/// Renders an AWS SAM `template.yaml` for deploying the Lambda Web Adapter container.
#[must_use]
pub fn render_lambda_sam_template(
    manifest: &Manifest,
    docker_context: &str,
    dockerfile: &str,
) -> String {
    let app = component_id(&manifest.app.name);
    let timeout_secs = (manifest.limits.request_timeout_ms / 1000).clamp(1, 900);
    let mem_mb = manifest
        .limits
        .max_memory_mb
        .saturating_mul(2)
        .clamp(128, 10_240);
    let (plain, secrets) = split_variables(manifest);

    let mut out = String::new();
    let _ = writeln!(out, "AWSTemplateFormatVersion: '2010-09-09'");
    let _ = writeln!(out, "Transform: AWS::Serverless-2016-10-31");
    let _ = writeln!(
        out,
        "Description: {} (laravel-wasi on AWS Lambda via Lambda Web Adapter)",
        manifest.app.name
    );
    let _ = writeln!(out, "Resources:");
    let _ = writeln!(out, "  LaravelAppFunction:");
    let _ = writeln!(out, "    Type: AWS::Serverless::Function");
    let _ = writeln!(out, "    Properties:");
    let _ = writeln!(out, "      FunctionName: {app}");
    let _ = writeln!(out, "      PackageType: Image");
    let _ = writeln!(out, "      Architectures:");
    let _ = writeln!(out, "        - x86_64");
    let _ = writeln!(out, "      MemorySize: {mem_mb}");
    let _ = writeln!(out, "      Timeout: {timeout_secs}");
    let _ = writeln!(out, "      FunctionUrlConfig:");
    let _ = writeln!(out, "        AuthType: NONE");
    let _ = writeln!(out, "        InvokeMode: BUFFERED");
    if !plain.is_empty() || !secrets.is_empty() {
        let _ = writeln!(out, "      Environment:");
        let _ = writeln!(out, "        Variables:");
        for (k, v) in &plain {
            let _ = writeln!(out, "          {k}: {}", json_string(v));
        }
        for key in &secrets {
            let _ = writeln!(
                out,
                "          # Secret `{key}`: inject via AWS Secrets Manager / SSM Parameter Store"
            );
        }
    }
    let _ = writeln!(out, "    Metadata:");
    let _ = writeln!(out, "      Dockerfile: {dockerfile}");
    let _ = writeln!(out, "      DockerContext: {docker_context}");
    let _ = writeln!(out, "      DockerTag: latest");
    let _ = writeln!(out, "Outputs:");
    let _ = writeln!(out, "  FunctionUrl:");
    let _ = writeln!(out, "    Description: Public HTTPS Function URL");
    let _ = writeln!(out, "    Value: !GetAtt LaravelAppFunctionUrl.FunctionUrl");
    out
}

/// Renders a Wasmer / Wasmer Edge WCGI `wasmer.toml` manifest from `laravel.toml`.
#[must_use]
pub fn render_wasmer_toml(manifest: &Manifest, wasm_path: &str, has_wasmer_subdir: bool) -> String {
    let mut out = String::new();
    let app_slug = component_id(&manifest.app.name);
    let build_cmd = if has_wasmer_subdir {
        "RUSTFLAGS=\"--cfg tokio_unstable\" cargo build --manifest-path wasmer/Cargo.toml --target wasm32-wasip1 --release"
    } else {
        "RUSTFLAGS=\"--cfg tokio_unstable\" cargo build --target wasm32-wasip1 --release"
    };

    out.push_str("# Generated by `laravel-wasi package wasmer` from `laravel.toml`.\n");
    out.push_str("#\n");
    out.push_str("# Build the WCGI module with stock rustc (no wasix-org/rust fork required):\n");
    let _ = writeln!(out, "#   rustup target add wasm32-wasip1");
    let _ = writeln!(out, "#   {build_cmd}");
    out.push_str("#\n");
    out.push_str("# Validate and build a .webc package for Wasmer Edge:\n");
    out.push_str("#   wasmer package build .\n");
    out.push_str("#\n");
    out.push_str(
        "# Deploy to Wasmer Edge (uses `app.yaml` in this directory and the WCGI runner below):\n",
    );
    out.push_str("#   wasmer deploy\n");
    out.push_str("#\n");
    out.push_str(
        "# Local testing on Wasmer 7.6.0 (note: `wasmer run .` only dispatches the WASI runner,\n",
    );
    out.push_str(
        "# not WCGI, so invoke the compiled .wasm directly with CGI environment variables):\n",
    );
    let _ = writeln!(
        out,
        "#   wasmer run --env REQUEST_METHOD=GET --env PATH_INFO=/up --env APP_KEY=<key> --env DATABASE_URL=wasi-sqlite::memory: --env SESSION_DRIVER=cookie {wasm_path}"
    );
    out.push_str("#\n");
    out.push_str(
        "# Note: `wasi-sqlite::memory:` is an ephemeral stateless demo (schema initialized per\n",
    );
    out.push_str(
        "# invocation; writes do not persist across CGI requests). Browser assets under\n",
    );
    out.push_str(
        "# `assets_dir` must be embedded in the WCGI entrypoint (as in `starter/wasmer`) or\n",
    );
    out.push_str("# hosted externally.\n\n");

    out.push_str("[package]\n");
    let _ = writeln!(
        out,
        "name = {}",
        toml_string(&format!("laravel-wasi/{app_slug}"))
    );
    out.push_str("version = \"0.1.0\"\n");
    let _ = writeln!(
        out,
        "description = {}",
        toml_string(&format!("{} (Wasmer WCGI)", manifest.app.name))
    );

    out.push_str("\n[[module]]\n");
    out.push_str("name = \"app\"\n");
    let _ = writeln!(out, "source = {}", toml_string(wasm_path));
    out.push_str("abi = \"wasi\"\n");

    out.push_str("\n[[command]]\n");
    out.push_str("name = \"wcgi\"\n");
    out.push_str("module = \"app\"\n");
    out.push_str("runner = \"https://webc.org/runner/wcgi\"\n");

    let (defaults, secrets) = split_variables(manifest);
    out.push_str("\n[command.annotations.wasi]\n");
    if !secrets.is_empty() {
        let _ = writeln!(
            out,
            "# Secrets omitted from wasmer.toml; supply via `app.yaml` or `wasmer deploy --env-file`: {}",
            secrets.join(", ")
        );
    }
    out.push_str("env = [\n");
    let mut emitted_session = false;
    let mut emitted_db = false;
    for (key, value) in &defaults {
        let resolved = match (key.as_str(), value.as_str()) {
            ("DATABASE_URL", "wasi-sqlite://default") => {
                emitted_db = true;
                "wasi-sqlite::memory:"
            }
            ("SESSION_DRIVER", "database") => {
                emitted_session = true;
                "cookie"
            }
            // Each request's database is new, without the cache's tables.
            ("CACHE_STORE", "database") => "memory",
            ("DATABASE_URL", other) => {
                emitted_db = true;
                other
            }
            ("SESSION_DRIVER", other) => {
                emitted_session = true;
                other
            }
            (_, other) => other,
        };
        let _ = writeln!(out, "    {},", toml_string(&format!("{key}={resolved}")));
    }
    if !emitted_db {
        out.push_str("    \"DATABASE_URL=wasi-sqlite::memory:\",\n");
    }
    if !emitted_session {
        out.push_str("    \"SESSION_DRIVER=cookie\",\n");
    }
    out.push_str("]\n");

    out
}

/// Renders a `laravel.toml` manifest targeting a WASI Preview 3 (`wasi:http/handler@0.3`)
/// component for `laravel-wasi-host` (Wasmtime 51+).
#[must_use]
pub fn render_wasip3_host_toml(
    manifest: &Manifest,
    component_source: &str,
    project_dir: &Path,
    out_dir: &Path,
    has_wasip3_subdir: bool,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Generated by `laravel-wasi package wasip3`.");
    let _ = writeln!(out, "#");
    let _ = writeln!(
        out,
        "# 1. Build the WASI Preview 3 (`wasi:http/handler@0.3`) component:"
    );
    if has_wasip3_subdir {
        let _ = writeln!(
            out,
            "#      RUSTFLAGS=\"--cfg tokio_unstable\" cargo build --manifest-path wasip3/Cargo.toml --target wasm32-wasip2 --release"
        );
    } else {
        let _ = writeln!(
            out,
            "#      RUSTFLAGS=\"--cfg tokio_unstable\" cargo build --target wasm32-wasip2 --release"
        );
    }
    let _ = writeln!(
        out,
        "# 2. Run on laravel-wasi-host (Wasmtime 51+ with native WASI 0.3 async + instance reuse):"
    );
    let _ = writeln!(
        out,
        "#      laravel-wasi-host --manifest laravel.toml --requests-per-instance 100"
    );
    let _ = writeln!(
        out,
        "# 3. Or run on Fermyon Spin 4.3+ using the generated spin.toml:"
    );
    let _ = writeln!(out, "#      spin up --from spin.toml\n");

    let mut packaged = manifest.clone();
    packaged.app.component = Some(component_source.to_owned());
    if let Some(assets_dir) = packaged.app.assets_dir.as_deref() {
        packaged.app.assets_dir = Some(path_relative_to_out(project_dir, out_dir, assets_dir));
    }

    for (name, db) in &mut packaged.database {
        if db.driver == DatabaseDriver::Sqlite {
            let source_path = db
                .path
                .clone()
                .unwrap_or_else(|| format!(".laravel/database/{name}.sqlite"));
            db.path = Some(path_relative_to_out(project_dir, out_dir, &source_path));
        }
    }

    for (label, kv) in &mut packaged.kv {
        let source_path = kv
            .path
            .clone()
            .unwrap_or_else(|| format!(".laravel/kv/{label}.sqlite"));
        kv.path = Some(path_relative_to_out(project_dir, out_dir, &source_path));
    }

    for (name, disk) in &mut packaged.storage.disks {
        if matches!(
            disk.driver,
            laravel_wasi_manifest::DiskDriver::Local | laravel_wasi_manifest::DiskDriver::Blob
        ) {
            let source_root = disk
                .root
                .clone()
                .unwrap_or_else(|| format!(".laravel/storage/{name}"));
            disk.root = Some(path_relative_to_out(project_dir, out_dir, &source_root));
        }
    }

    for (key, spec) in &mut packaged.variables {
        if let VariableSpec::Detailed(binding) = spec
            && binding.secret
        {
            binding.default = None;
            if binding.env.is_none() {
                binding.env = Some(key.clone());
            }
        }
    }

    if let Ok(serialized) = toml::to_string_pretty(&packaged) {
        out.push_str(&serialized);
    }

    out
}

/// Renders a Wasmer Edge `app.yaml` manifest for `wasmer deploy`.
#[must_use]
pub fn render_wasmer_app_yaml(manifest: &Manifest) -> String {
    let mut out = String::new();
    let app_slug = component_id(&manifest.app.name);
    let (_defaults, secrets) = split_variables(manifest);

    out.push_str("# Generated by `laravel-wasi package wasmer` from `laravel.toml`.\n");
    out.push_str("# Deploy to Wasmer Edge with: wasmer deploy\n");
    out.push_str("kind: wasmer.io/App.v0\n");
    let _ = writeln!(out, "name: {app_slug}");
    out.push_str("package: .\n");
    if !secrets.is_empty() {
        out.push_str(
            "# Provide secret values via `wasmer deploy --env-file .env` or Wasmer Edge secrets:\n",
        );
        out.push_str("# env:\n");
        for secret in &secrets {
            let _ = writeln!(out, "#   {secret}: \"<set-via-env-file>\"");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_MANIFEST: &str = r#"
[app]
name = "demo-app"
component = "target/wasm32-wasip2/release/demo-app.wasm"
assets_dir = "public/build"

[database.default]
driver = "d1"

[kv.default]
driver = "sqlite"

[storage]
default_disk = "uploads"

[storage.disks.uploads]
driver = "r2"
bucket = "demo-uploads"

[queue]
driver = "cloudflare-queues"
max_jobs = 15

[schedule]
enabled = true
crons = ["*/5 * * * *"]

[variables]
APP_NAME = "Demo App"
APP_ENV = { env = "APP_ENV", default = "production" }
APP_KEY = { env = "APP_KEY", secret = true }

[outbound]
allowed_hosts = ["https://api.resend.com", "postgres://db.internal:5432", "udp://metrics.internal:8125"]

[limits]
max_memory_mb = 256
request_timeout_ms = 45000

[deploy.spin]
route = "/app/..."

[deploy.cloudflare]
compatibility_date = "2026-06-01"
d1_database_id = "11111111-2222-3333-4444-555555555555"
kv_namespace_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

[deploy.oci]
port = 9000

[deploy.azure]
route_prefix = "api"
"#;

    #[test]
    fn spin_packager_renders_manifest_and_hides_secrets() {
        let manifest = Manifest::from_toml_str(SAMPLE_MANIFEST).unwrap();
        let spin = render_spin_toml(&manifest, "target/wasm32-wasip2/release/demo-app.wasm");
        assert!(spin.contains("spin_manifest_version = 2"));
        assert!(spin.contains("route = \"/app/...\""));
        assert!(spin.contains("key_value_stores = [\"default\"]"));
        assert!(spin.contains(
            "allowed_outbound_hosts = [\"https://api.resend.com\", \"tcp://db.internal:5432\", \"udp://metrics.internal:8125\"]"
        ));
        assert!(spin.contains("APP_NAME = \"Demo App\""));
        assert!(spin.contains("APP_ENV = \"production\""));
        assert!(spin.contains("# APP_KEY ="));
        assert!(spin.contains("LARAVEL_CLIENT_ADDR_HEADER = \"spin-client-addr\""));
    }

    #[test]
    fn spin_packager_takes_the_client_address_only_from_spins_header() {
        let manifest = Manifest::from_toml_str(&format!(
            "{SAMPLE_MANIFEST}\n[variables.LARAVEL_CLIENT_ADDR_HEADER]\ndefault = \"x-client\"\n"
        ))
        .unwrap();
        let spin = render_spin_toml(&manifest, "app.wasm");
        assert!(spin.contains("LARAVEL_CLIENT_ADDR_HEADER = \"spin-client-addr\""));
        assert_eq!(spin.matches("LARAVEL_CLIENT_ADDR_HEADER").count(), 1);
    }

    #[test]
    fn worker_names_fit_a_workers_dev_address() {
        let long = "a".repeat(62);
        for (app, worker) in [
            ("shop", "shop"),
            ("My_Shop-2", "my-shop-2"),
            ("_shop-", "shop"),
            ("__", "app"),
            (&format!("{long}_b"), &long),
        ] {
            assert_eq!(worker_name(app), worker, "{app}");
        }
    }

    #[test]
    fn workers_packager_renders_d1_kv_r2_queues_and_crons() {
        let manifest = Manifest::from_toml_str(SAMPLE_MANIFEST).unwrap();
        let wrangler = render_wrangler_toml(
            &manifest,
            &d1_databases(&manifest, Path::new("none"), Path::new("dist")).unwrap(),
            Some("../../workers"),
            Some("workers"),
            Some("../../public"),
        );
        assert!(wrangler.contains("main = \"../../workers/build/worker/shim.mjs\""));
        assert!(wrangler.contains("cwd = \"workers\""));
        assert!(wrangler.contains("[assets]\ndirectory = \"../../public\""));
        assert!(wrangler.contains("compatibility_date = \"2026-06-01\""));
        assert!(wrangler.contains("[[d1_databases]]"));
        assert!(wrangler.contains("database_id = \"11111111-2222-3333-4444-555555555555\""));
        assert!(wrangler.contains("migrations_dir = \"migrations\""));
        assert!(wrangler.contains("[[kv_namespaces]]"));
        assert!(wrangler.contains("[[r2_buckets]]"));
        assert!(wrangler.contains("bucket_name = \"demo-uploads\""));
        assert!(wrangler.contains("[[queues.producers]]"));
        assert!(wrangler.contains("max_batch_size = 15"));
        assert!(wrangler.contains("crons = [\"*/5 * * * *\"]"));
        assert!(wrangler.contains("# Secret: run `wrangler secret put APP_KEY`"));
    }

    #[test]
    fn oci_ec2_azure_and_gcp_packagers_render_valid_outputs() {
        let manifest = Manifest::from_toml_str(SAMPLE_MANIFEST).unwrap();

        let oci = render_oci_dockerfile(&manifest, "build/custom.wasm", false);
        assert!(oci.contains("EXPOSE 9000"));
        assert!(oci.contains("COPY build/custom.wasm /app/app.wasm"));
        assert!(oci.contains("COPY public/build /app/public/build"));
        assert!(oci.contains(
            "ENTRYPOINT [\"laravel-wasi-host\", \"--manifest\", \"/app/laravel.toml\", \"--listen\", \"0.0.0.0:9000\", \"/app/app.wasm\"]"
        ));

        let cloud_run = render_oci_dockerfile(&manifest, "build/custom.wasm", true);
        assert!(cloud_run.contains(
            "CMD [\"sh\", \"-c\", \"exec laravel-wasi-host --manifest /app/laravel.toml --listen 0.0.0.0:${PORT:-9000} /app/app.wasm\"]"
        ));

        let manifest_unit = render_systemd_unit(&manifest, None);
        assert!(manifest_unit.contains(
            "ExecStart=/usr/local/bin/laravel-wasi-host --manifest /srv/demo-app/laravel.toml --listen 0.0.0.0:9000\n"
        ));
        assert!(manifest_unit.contains("MemoryMax=512M"));

        let source = "[app]\nname = \"shop\"\n[database.default]\ndriver = \"sqlite\"\npath = \"../shared 100%/shop.sqlite\"\n";
        let elsewhere = render_systemd_unit(&Manifest::from_toml_str(source).unwrap(), None);
        assert!(
            elsewhere.contains("\nReadWritePaths=\"/srv/shop/storage\" \"/srv/shared 100%%\"\n"),
            "{elsewhere}"
        );
        let below = source.replace("../shared 100%", "storage/db");
        let below = render_systemd_unit(&Manifest::from_toml_str(&below).unwrap(), None);
        assert!(
            below.contains("\nReadWritePaths=\"/srv/shop/storage\"\n"),
            "{below}"
        );

        let override_unit = render_systemd_unit(&manifest, Some("build/prod release%1$v.wasm"));
        assert!(override_unit.contains(
            "ExecStart=/usr/local/bin/laravel-wasi-host --manifest /srv/demo-app/laravel.toml --listen 0.0.0.0:9000 \"/srv/demo-app/build/prod release%%1$$v.wasm\"\n"
        ));

        let azure = render_azure_host_json(&manifest);
        assert!(azure.contains("\"routePrefix\": \"api\""));
        assert!(azure.contains("\"defaultExecutablePath\": \"laravel-wasi-host\""));
        assert!(azure.contains("\"127.0.0.1:%FUNCTIONS_CUSTOMHANDLER_PORT%\""));

        let gcp = render_gcp_service_yaml(&manifest);
        assert!(gcp.contains("kind: Service"));
        assert!(gcp.contains("timeoutSeconds: 45"));
        assert!(gcp.contains("memory: 512Mi"));
        assert!(gcp.contains("containerPort: 9000"));
        assert!(gcp.contains("# Secret `APP_KEY`"));

        assert_eq!(
            PackageTarget::parse("lambda").unwrap(),
            PackageTarget::Lambda
        );
        assert_eq!(
            PackageTarget::parse("aws-lambda").unwrap(),
            PackageTarget::Lambda
        );
        let lambda_df = render_lambda_dockerfile(&manifest, "build/custom.wasm");
        assert!(lambda_df.contains("public.ecr.aws/awsguru/aws-lambda-adapter:0.9.1"));
        assert!(lambda_df.contains("/opt/extensions/lambda-adapter"));
        assert!(lambda_df.contains("RUN ln -s /tmp/.laravel /app/.laravel"));
        assert!(lambda_df.contains(
            "ENTRYPOINT [\"sh\", \"-c\", \"mkdir -p /tmp/.laravel && exec laravel-wasi-host"
        ));
        assert!(lambda_df.contains("ENV PORT=9000"));
        assert!(lambda_df.contains("ENV AWS_LWA_READINESS_CHECK_PATH=/up"));
        assert!(lambda_df.contains("COPY build/custom.wasm /app/app.wasm"));

        let lambda_sam = render_lambda_sam_template(&manifest, "../..", "dist/lambda/Dockerfile");
        assert!(lambda_sam.contains("Type: AWS::Serverless::Function"));
        assert!(lambda_sam.contains("PackageType: Image"));
        assert!(lambda_sam.contains("MemorySize: 512"));
        assert!(lambda_sam.contains("Timeout: 45"));
        assert!(lambda_sam.contains("Dockerfile: dist/lambda/Dockerfile"));
        assert!(lambda_sam.contains("DockerContext: ../.."));
        assert!(lambda_sam.contains("# Secret `APP_KEY`"));
    }

    #[test]
    fn lambda_packaging_requires_opt_in_for_sqlite_databases() {
        let dir = std::env::temp_dir().join(format!(
            "laravel-wasi-lambda-sqlite-guard-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let manifest_path = dir.join("laravel.toml");
        fs::write(
            &manifest_path,
            r#"
[app]
name = "sqlite-lambda"
component = "target/wasm32-wasip2/release/sqlite-lambda.wasm"

[database.default]
driver = "sqlite"
"#,
        )
        .unwrap();

        let out_dir = dir.join("dist").join("lambda");
        let base_opts = PackageOptions {
            target: PackageTarget::Lambda,
            manifest: Some(manifest_path.clone()),
            out_dir: Some(out_dir.clone()),
            component_override: None,
            force: true,
            allow_ephemeral_sqlite: false,
        };

        let err = package_manifest(&base_opts).unwrap_err();
        assert!(err.contains("--allow-ephemeral-sqlite"), "{err}");
        assert!(err.contains("default"), "{err}");
        assert!(
            !out_dir.exists(),
            "refused Lambda packaging should not create output directory"
        );

        let opt_in_opts = PackageOptions {
            allow_ephemeral_sqlite: true,
            ..base_opts
        };
        let written = package_manifest(&opt_in_opts).unwrap();
        assert_eq!(written.len(), 3);
        assert!(out_dir.join("Dockerfile").is_file());
        assert!(out_dir.join("template.yaml").is_file());

        // Switching to a durable database succeeds without `--allow-ephemeral-sqlite`.
        fs::write(
            &manifest_path,
            r#"
[app]
name = "pg-lambda"
component = "target/wasm32-wasip2/release/pg-lambda.wasm"

[database.default]
driver = "postgres"
url_env = "DATABASE_URL"
"#,
        )
        .unwrap();
        let pg_out = dir.join("dist").join("lambda-pg");
        let pg_written = package_manifest(&PackageOptions {
            target: PackageTarget::Lambda,
            manifest: Some(manifest_path),
            out_dir: Some(pg_out.clone()),
            component_override: None,
            force: true,
            allow_ephemeral_sqlite: false,
        })
        .unwrap();
        assert_eq!(pg_written.len(), 3);
        assert!(pg_out.join("Dockerfile").is_file());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasmer_packaging_generates_wcgi_manifest_and_app_yaml() {
        assert_eq!(
            PackageTarget::parse("wasmer").unwrap(),
            PackageTarget::Wasmer
        );
        assert_eq!(
            PackageTarget::parse("wasmer-edge").unwrap(),
            PackageTarget::Wasmer
        );
        assert_eq!(PackageTarget::parse("wcgi").unwrap(), PackageTarget::Wasmer);

        let dir =
            std::env::temp_dir().join(format!("laravel-wasi-wasmer-pkg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("wasmer")).unwrap();
        fs::write(
            dir.join("wasmer").join("Cargo.toml"),
            "[package]\nname = \"w\"\n",
        )
        .unwrap();
        let manifest_path = dir.join("laravel.toml");
        fs::write(
            &manifest_path,
            r#"
[app]
name = "laravel-wasi-starter"
component = "target/wasm32-wasip2/release/laravel-wasi-starter.wasm"

[variables]
APP_ENV = { env = "APP_ENV", default = "production" }
APP_KEY = { env = "APP_KEY", secret = true }
DATABASE_URL = { env = "DATABASE_URL", default = "wasi-sqlite://default" }
SESSION_DRIVER = { env = "SESSION_DRIVER", default = "database" }
CACHE_STORE = { env = "CACHE_STORE", default = "database" }
"#,
        )
        .unwrap();

        let out_dir = dir.join("dist").join("wasmer");
        let written = package_manifest(&PackageOptions {
            target: PackageTarget::Wasmer,
            manifest: Some(manifest_path),
            out_dir: Some(out_dir.clone()),
            component_override: None,
            force: true,
            allow_ephemeral_sqlite: false,
        })
        .unwrap();
        assert_eq!(written.len(), 2);

        let wasmer_toml = fs::read_to_string(out_dir.join("wasmer.toml")).unwrap();
        assert!(wasmer_toml.contains("runner = \"https://webc.org/runner/wcgi\""));
        assert!(wasmer_toml.contains("wasmer package build ."));
        assert!(wasmer_toml.contains("wasmer deploy"));
        assert!(wasmer_toml.contains("REQUEST_METHOD=GET"));
        assert!(wasmer_toml.contains("wasm32-wasip1"));
        assert!(wasmer_toml.contains("SESSION_DRIVER=cookie"));
        assert!(wasmer_toml.contains("CACHE_STORE=memory"));
        assert!(wasmer_toml.contains("DATABASE_URL=wasi-sqlite::memory:"));
        assert!(!wasmer_toml.contains("\"APP_KEY="));

        let app_yaml = fs::read_to_string(out_dir.join("app.yaml")).unwrap();
        assert!(app_yaml.contains("kind: wasmer.io/App.v0"));
        assert!(app_yaml.contains("package: ."));
        assert!(app_yaml.contains("APP_KEY"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasip3_packaging_generates_host_and_spin_manifests() {
        assert_eq!(
            PackageTarget::parse("wasip3").unwrap(),
            PackageTarget::Wasip3
        );
        assert_eq!(PackageTarget::parse("p3").unwrap(), PackageTarget::Wasip3);
        assert_eq!(
            PackageTarget::parse("spin-p3").unwrap(),
            PackageTarget::Wasip3
        );

        let dir =
            std::env::temp_dir().join(format!("laravel-wasi-wasip3-pkg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("wasip3")).unwrap();
        fs::write(
            dir.join("wasip3").join("Cargo.toml"),
            "[package]\nname = \"laravel-wasi-starter-wasip3\"\n",
        )
        .unwrap();
        let manifest_path = dir.join("laravel.toml");
        fs::write(
            &manifest_path,
            r#"
[app]
name = "laravel-wasi-starter"
component = "target/wasm32-wasip2/release/laravel-wasi-starter.wasm"
assets_dir = "public/build"

[database.default]
driver = "sqlite"

[variables]
APP_ENV = { env = "APP_ENV", default = "production" }
APP_KEY = { env = "APP_KEY", secret = true }
"#,
        )
        .unwrap();

        let out_dir = dir.join("dist").join("wasip3");
        let written = package_manifest(&PackageOptions {
            target: PackageTarget::Wasip3,
            manifest: Some(manifest_path),
            out_dir: Some(out_dir.clone()),
            component_override: None,
            force: true,
            allow_ephemeral_sqlite: false,
        })
        .unwrap();
        assert_eq!(written.len(), 2);

        let host_toml = fs::read_to_string(out_dir.join("laravel.toml")).unwrap();
        assert!(host_toml.contains("laravel_wasi_starter_wasip3.wasm"));
        assert!(host_toml.contains("laravel-wasi-host --manifest laravel.toml"));
        assert!(host_toml.contains("[database.default]"));
        let parsed = Manifest::from_toml_str(&host_toml).unwrap();
        assert_eq!(
            parsed.database["default"].path.as_deref(),
            Some("../../.laravel/database/default.sqlite")
        );

        let spin_toml = fs::read_to_string(out_dir.join("spin.toml")).unwrap();
        assert!(spin_toml.contains("spin_manifest_version = 2"));
        assert!(spin_toml.contains("laravel_wasi_starter_wasip3.wasm"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wasip3_packaging_preserves_postgres_sqlite_paths_triggers_and_strips_secret_defaults() {
        let dir = std::env::temp_dir().join(format!(
            "laravel-wasi-wasip3-pkg-full-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("wasip3")).unwrap();
        fs::write(
            dir.join("wasip3").join("Cargo.toml"),
            "[package]\nname = \"my-p3-app\"\n",
        )
        .unwrap();
        let manifest_path = dir.join("laravel.toml");
        fs::write(
            &manifest_path,
            r#"
[app]
name = "my-p3-app"
component = "target/wasm32-wasip2/release/my-p3-app.wasm"
assets_dir = "public/build"

[database.primary]
driver = "postgres"
url_env = "DATABASE_URL"
tls = "disable"

[database.local_default]
driver = "sqlite"

[database.local_custom]
driver = "sqlite"
path = "storage/app.sqlite"

[storage.disks.uploads]
driver = "blob"

[queue]
driver = "database"
poll_interval_ms = 2500

[schedule]
enabled = true

[variables]
APP_ENV = { env = "APP_ENV", default = "production" }
APP_KEY = { env = "APP_KEY", default = "base64:TOPSECRETDEFAULTVALUE==", secret = true }
DEFAULT_ONLY_SECRET = { default = "ONLYINDEFAULT", secret = true }
"#,
        )
        .unwrap();

        let out_dir = dir.join("dist").join("wasip3");
        package_manifest(&PackageOptions {
            target: PackageTarget::Wasip3,
            manifest: Some(manifest_path),
            out_dir: Some(out_dir.clone()),
            component_override: None,
            force: true,
            allow_ephemeral_sqlite: false,
        })
        .unwrap();

        let host_toml = fs::read_to_string(out_dir.join("laravel.toml")).unwrap();
        assert!(
            !host_toml.contains("TOPSECRETDEFAULTVALUE") && !host_toml.contains("ONLYINDEFAULT"),
            "secret defaults must never be copied into deployment artifacts:\n{host_toml}"
        );

        let parsed = Manifest::from_toml_str(&host_toml)
            .expect("packaged wasip3 laravel.toml must parse and validate cleanly");
        assert_eq!(
            parsed.database["primary"].url_env.as_deref(),
            Some("DATABASE_URL")
        );
        assert_eq!(
            parsed.database["local_default"].path.as_deref(),
            Some("../../.laravel/database/local_default.sqlite")
        );
        assert_eq!(
            parsed.database["local_custom"].path.as_deref(),
            Some("../../storage/app.sqlite")
        );
        assert_eq!(
            parsed.storage.disks["uploads"].root.as_deref(),
            Some("../../.laravel/storage/uploads")
        );
        match &parsed.variables["DEFAULT_ONLY_SECRET"] {
            VariableSpec::Detailed(b) => {
                assert!(b.secret);
                assert_eq!(b.env.as_deref(), Some("DEFAULT_ONLY_SECRET"));
                assert_eq!(b.default, None);
            }
            other => panic!("expected detailed secret binding, got {other:?}"),
        }
        assert!(parsed.queue.is_some());
        assert_eq!(parsed.queue.as_ref().unwrap().poll_interval_ms, 2500);
        assert!(parsed.schedule.as_ref().is_some_and(|s| s.enabled));

        let _ = fs::remove_dir_all(&dir);
    }
}
