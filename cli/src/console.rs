//! `laravel-wasi console` and console command shortcuts (`migrate`, `db:seed`, `route:list`, ...).
//!
//! Wraps `laravel_wasi_host_core::console` so commands run either in-process against the
//! compiled WASI component or remotely against a running `spin up` / `wasmtime serve` / host URL.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use laravel_wasi_host_core::{Host, console};

use crate::project_env::ProjectEnv;
use crate::{build, find_manifest, parse_env_arg};

const USAGE: &str = "\
Usage: laravel-wasi console [options] -- <command> [args...]
       laravel-wasi <migrate|migrate:fresh|migrate:status|db:seed|route:list|inspire> [options] [args...]

Runs an application console command inside the WASI component over the signed
POST /__laravel/console bridge and exits with the command's exit code.
Manifest variables read their host sources from this process's environment,
then from the .env file beside laravel.toml; other .env entries reach the guest.

Options:
  --manifest <path>           Path to laravel.toml [default: ./laravel.toml, optional with --url]
  --component <path>          Override the compiled .wasm component path
  --url <site>                Send to an already-running host (https:// or loopback http://)
  --allow-plaintext           Allow non-loopback http:// with --url
  --env <NAME[=value]>        Pass or override a guest environment variable (repeatable)
  --network                   Allow all outbound hosts in-process
  --request-timeout <secs>    Override the request timeout [default: manifest or 30s]
  -h, --help                  Show this help";

struct ConsoleArgs {
    manifest: Option<PathBuf>,
    component: Option<PathBuf>,
    url: Option<String>,
    allow_plaintext: bool,
    env: Vec<(String, String)>,
    network: bool,
    request_timeout: Option<Duration>,
    argv: Vec<String>,
}

pub async fn run(args: &[String]) -> ExitCode {
    match parse(args, None) {
        Ok(None) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Some(parsed)) => execute(parsed).await,
        Err(msg) => {
            eprintln!("laravel-wasi console: {msg}");
            ExitCode::from(2)
        }
    }
}

pub async fn run_shortcut(command: &str, args: &[String]) -> ExitCode {
    match parse(args, Some(command)) {
        Ok(None) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Some(parsed)) => execute(parsed).await,
        Err(msg) => {
            eprintln!("laravel-wasi {command}: {msg}");
            ExitCode::from(2)
        }
    }
}

fn parse(args: &[String], shortcut: Option<&str>) -> Result<Option<ConsoleArgs>, String> {
    let mut manifest = None;
    let mut component = None;
    let mut url = None;
    let mut allow_plaintext = false;
    let mut env = Vec::new();
    let mut network = false;
    let mut request_timeout = None;
    let mut argv = Vec::new();

    if let Some(cmd) = shortcut {
        argv.push(cmd.to_owned());
    }

    let mut i = 0;
    let mut after_sep = false;
    while i < args.len() {
        let arg = &args[i];
        if after_sep {
            argv.push(arg.clone());
            i += 1;
            continue;
        }
        let next = |i: &mut usize, flag: &str| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("`{flag}` requires a value"))
        };
        match arg.as_str() {
            "--" => after_sep = true,
            "-h" | "--help" => return Ok(None),
            "--manifest" => manifest = Some(PathBuf::from(next(&mut i, "--manifest")?)),
            "--component" => component = Some(PathBuf::from(next(&mut i, "--component")?)),
            "--url" => url = Some(next(&mut i, "--url")?),
            "--allow-plaintext" => allow_plaintext = true,
            "--network" => network = true,
            "--env" => env.push(parse_env_arg(&next(&mut i, "--env")?)?),
            "--request-timeout" => {
                let raw = next(&mut i, "--request-timeout")?;
                let secs: u64 = raw
                    .parse()
                    .map_err(|_| format!("`{raw}` is not a valid number of seconds"))?;
                request_timeout = Some(Duration::from_secs(secs));
            }
            other if shortcut.is_some() => argv.push(other.to_owned()),
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown option `{other}` (use `--` before command flags)"
                ));
            }
            other => argv.push(other.to_owned()),
        }
        i += 1;
    }

    if argv.is_empty() {
        return Err(format!("missing command after `--`\n\n{USAGE}"));
    }

    Ok(Some(ConsoleArgs {
        manifest,
        component,
        url,
        allow_plaintext,
        env,
        network,
        request_timeout,
        argv,
    }))
}

async fn execute(args: ConsoleArgs) -> ExitCode {
    let outcome = if let Some(site) = &args.url {
        // The manifest is optional here: the key may come from `--env` alone.
        let manifest_path = match &args.manifest {
            Some(path) => match find_manifest(Some(path)) {
                Ok(path) => Some(path),
                Err(msg) => {
                    eprintln!("laravel-wasi console: {msg}");
                    return ExitCode::FAILURE;
                }
            },
            None => find_manifest(None).ok(),
        };
        let (env_vars, timeout) = if let Some(manifest_path) = &manifest_path {
            match ProjectEnv::load(manifest_path).remote_console_config(manifest_path, &args.env) {
                Ok(cfg) => (cfg.env, args.request_timeout.unwrap_or(cfg.request)),
                Err(err) => {
                    eprintln!("laravel-wasi console: {err}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            (
                args.env.clone(),
                args.request_timeout.unwrap_or(Duration::from_secs(30)),
            )
        };
        let key = match console::signing_key(&env_vars) {
            Ok(key) => key,
            Err(err) => {
                eprintln!("laravel-wasi console: {err:#}");
                return ExitCode::FAILURE;
            }
        };
        console::run_at(site, &key, &args.argv, timeout, args.allow_plaintext).await
    } else {
        let manifest_path = match find_manifest(args.manifest.as_deref()) {
            Ok(p) => p,
            Err(msg) => {
                eprintln!("laravel-wasi console: {msg}");
                return ExitCode::FAILURE;
            }
        };
        let mut config =
            match ProjectEnv::load(&manifest_path).manifest_config(&manifest_path, &args.env) {
                Ok(cfg) => cfg,
                Err(err) => {
                    eprintln!("laravel-wasi console: {err}");
                    return ExitCode::FAILURE;
                }
            };
        if args.network {
            config.options.network = true;
        }
        if let Some(timeout) = args.request_timeout {
            config.options.limits.request = timeout;
        }
        let component_path = match args.component.or(config.component) {
            Some(path) => path,
            None => {
                eprintln!(
                    "laravel-wasi console: `app.component` is not set in `{}` and no `--component` was given",
                    manifest_path.display()
                );
                return ExitCode::FAILURE;
            }
        };
        build::warn_if_outdated(&component_path);
        let host = match Host::load(&component_path, config.options) {
            Ok(host) => host,
            Err(err) => {
                eprintln!("laravel-wasi console: {err:#}");
                return ExitCode::FAILURE;
            }
        };
        console::run(&host, &args.argv).await
    };

    match outcome {
        Ok(out) => {
            // A reader that has gone, as in `laravel-wasi route:list | head -1`, is no failure of
            // the command: `print!` would panic on it.
            let _ = std::io::stdout().write_all(out.stdout.as_bytes());
            let _ = std::io::stderr().write_all(out.stderr.as_bytes());
            ExitCode::from(u8::try_from(out.exit_code).unwrap_or(1))
        }
        Err(err) => {
            eprintln!("laravel-wasi console: {err:#}");
            ExitCode::FAILURE
        }
    }
}
