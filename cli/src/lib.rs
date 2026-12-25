//! The `laravel-wasi` CLI library: project scaffolding, multi-target builds, embedded Wasmtime
//! dev server with watch/rebuild, toolchain diagnostics, console bridge, and `make:*` generators.

use std::env::VarError;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub mod build;
pub mod console;
pub mod doctor;
pub mod make;
pub mod new;
pub mod package;
mod project_env;
pub mod serve;

const USAGE: &str = "\
Usage: laravel-wasi <command> [options]

Commands:
  new <name>            Scaffold a new Laravel-WASI application
  build                 Build for wasi, workers, or native
  serve                 Build and serve locally with the embedded host (watches for changes)
  doctor                Check Rust, wasm targets, wasi-sdk, Wasmtime, Spin, and Workers tooling
  package <target>      Generate deployment artifacts (spin, workers, oci, ec2, lambda, azure, gcp, wasmer, wasip3)
  console -- <cmd...>   Run an application command over the signed console bridge

Console shortcuts (forwarded over the console bridge):
  migrate, migrate:fresh, migrate:status, db:seed, route:list, inspire

Generators (file templates):
  make:model <Name>       Generate a model (with optional --migration, --factory, --policy)
  make:handler <Name>     Generate an HTTP handler (with optional --resource)
  make:migration <name>   Generate a database migration (with optional --create <table>)
  make:job <Name>         Generate a queued job
  make:middleware <Name>  Generate HTTP middleware
  make:policy <Name>      Generate an authorization policy (with optional --model <Model>)
  make:command <Name>     Generate a console command (with optional --signature <sig>)

Run `laravel-wasi <command> --help` for command-specific options.";

/// Dispatches CLI arguments and returns the process exit code.
pub async fn run(args: &[String]) -> ExitCode {
    let Some((command, rest)) = args.split_first() else {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    };

    match command.as_str() {
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        "-V" | "--version" => {
            println!("laravel-wasi {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "new" => run_result(new::run(rest)),
        "build" => run_result(build::run(rest)),
        "serve" => run_result(serve::run(rest).await),
        "doctor" => doctor::run(rest),
        "package" => run_result(package::run(rest)),
        "console" => console::run(rest).await,
        "migrate" | "migrate:fresh" | "migrate:status" | "db:seed" | "route:list" | "inspire" => {
            console::run_shortcut(command, rest).await
        }
        cmd if cmd.starts_with("make:") => run_result(make::run(cmd, rest)),
        other => {
            eprintln!("laravel-wasi: unknown command `{other}`\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run_result(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) if message.is_empty() => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("laravel-wasi: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Parses `--env NAME` (from this process's environment) or `--env NAME=value`.
pub(crate) fn parse_env_arg(value: &str) -> Result<(String, String), String> {
    match value.split_once('=') {
        Some((name, val)) => {
            if name.is_empty() {
                return Err("`--env` requires a variable name before `=`".into());
            }
            Ok((name.to_owned(), val.to_owned()))
        }
        None => match std::env::var(value) {
            Ok(given) => Ok((value.to_owned(), given)),
            Err(VarError::NotPresent) => Err(format!(
                "`--env {value}` reads `{value}` from this process's environment, where it is not set; \
                 set it or pass `--env {value}=<value>`"
            )),
            Err(VarError::NotUnicode(_)) => Err(format!(
                "`{value}` in this process's environment is not valid UTF-8"
            )),
        },
    }
}

/// Locates `laravel.toml` starting from an explicit path or the current directory.
pub(crate) fn find_manifest(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(format!("manifest `{}` does not exist", path.display()));
    }
    let cwd =
        std::env::current_dir().map_err(|e| format!("couldn't read current directory: {e}"))?;
    let candidate = cwd.join("laravel.toml");
    if candidate.is_file() {
        Ok(candidate)
    } else {
        Err(format!(
            "no `laravel.toml` found in `{}`; pass `--manifest <path>` or run from an app directory",
            cwd.display()
        ))
    }
}

/// Locates `wasi-sdk` by checking `WASI_SDK_PATH`, `<project>/.wasi-sdk`, parent `.wasi-sdk`, and `/opt/wasi-sdk`.
///
/// A `.wasi-sdk` directory is where `scripts/install-wasi-sdk.sh` puts it, so one in the project or
/// above it is used, as that checkout's build scripts are; `build` says so when it does. Set
/// `WASI_SDK_PATH` to choose another.
pub(crate) fn find_wasi_sdk(start_dir: Option<&Path>) -> Option<PathBuf> {
    // The compiler runs in other directories, which a relative path would start from.
    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(path) = std::env::var("WASI_SDK_PATH") {
        let dir = absolute(Path::new(&path));
        if dir.join("bin/clang").is_file() {
            return Some(dir);
        }
    }
    if let Some(start) = start_dir {
        for ancestor in absolute(start).ancestors() {
            let candidate = ancestor.join(".wasi-sdk");
            if candidate.join("bin/clang").is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors() {
            let candidate = ancestor.join(".wasi-sdk");
            if candidate.join("bin/clang").is_file() {
                return Some(candidate);
            }
        }
    }
    let opt = PathBuf::from("/opt/wasi-sdk");
    if opt.join("bin/clang").is_file() {
        return Some(opt);
    }
    None
}
