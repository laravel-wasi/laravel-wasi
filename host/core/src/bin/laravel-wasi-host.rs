//! Serves a `wasi:http` component with the laravel-wasi host, or runs one of its application's commands
//! in it. The `laravel-wasi` command line (task E5) will wrap this; until then it is how the host is
//! run.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use laravel_wasi_host_core::{Host, ManifestConfig, Options, console, shutdown_signal};

const USAGE: &str = "\
Usage: laravel-wasi-host [component.wasm] [options]
       laravel-wasi-host console [component.wasm] [options] [--url <site>] -- <command> [arguments]

`console` runs one of the application's commands, such as `migrate --force`, `db:seed --force` or
`route:list`, in the component over its signed console bridge, and exits with the command's exit
code. The request is signed with the guest's `LARAVEL_WASI_INTERNAL_KEY` or `APP_KEY`. Without
`--url`, the component runs in this process; with it, the request goes to the component served at
that http:// address, under `spin up` or `wasmtime serve` for instance.

Options:
  --manifest <path>             Load laravel.toml (may supply app.component)
  --listen <addr>               The address to listen on [default: 127.0.0.1:8000]
  --env <NAME=value>            A variable of the guest's environment; may be repeated
  --network                     Let the guest reach any host, not only [outbound].allowed_hosts
  --memory-limit <MiB>          The most memory an instance may have [without manifest: 512]
  --request-timeout <seconds>   How long a request may take [default: 30]
  --idle-timeout <seconds>      How long an instance waits for its next request [default: 60]
  --requests-per-instance <n>   How many requests an instance answers [default: 1]
  --concurrent-requests <n>     How many requests are answered at once [default: 64]
  --shutdown-timeout <seconds>  How long requests in flight get to finish on shutdown [default: 30]";

struct Arguments {
    component: Option<PathBuf>,
    listen: SocketAddr,
    options: Options,
}

fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Arguments, String> {
    let mut component = None;
    let mut manifest = None;
    let mut listen = SocketAddr::from(([127, 0, 0, 1], 8000));
    let mut options = Options::default();
    let mut memory = None;
    let mut request_timeout = None;
    let mut concurrency = None;

    while let Some(argument) = arguments.next() {
        let mut value = || {
            arguments
                .next()
                .ok_or_else(|| format!("`{argument}` needs a value"))
        };
        let number = |value: String| {
            value
                .parse::<u64>()
                .map_err(|_| format!("`{value}` isn't a whole number"))
        };
        let count =
            |value: String| usize::try_from(number(value)?).map_err(|error| error.to_string());
        match argument.as_str() {
            "--manifest" => manifest = Some(PathBuf::from(value()?)),
            "--listen" => {
                let value = value()?;
                listen = value
                    .parse()
                    .map_err(|_| format!("`{value}` isn't an address such as 127.0.0.1:8000"))?;
            }
            "--env" => {
                let value = value()?;
                let (name, value) = value
                    .split_once('=')
                    .ok_or_else(|| format!("`{value}` isn't NAME=value"))?;
                options.env.push((name.to_owned(), value.to_owned()));
            }
            "--network" => options.network = true,
            "--memory-limit" => {
                memory = Some(
                    count(value()?)?
                        .checked_mul(1024 * 1024)
                        .ok_or("memory limit is too large for this host")?,
                );
            }
            "--request-timeout" => request_timeout = Some(Duration::from_secs(number(value()?)?)),
            "--idle-timeout" => options.limits.idle = Duration::from_secs(number(value()?)?),
            "--requests-per-instance" => options.limits.requests_per_instance = count(value()?)?,
            "--concurrent-requests" => concurrency = Some(count(value()?)?),
            "--shutdown-timeout" => {
                options.limits.shutdown = Duration::from_secs(number(value()?)?)
            }
            "-h" | "--help" => return Err(String::new()),
            option if option.starts_with('-') => return Err(format!("unknown option `{option}`")),
            _ if component.is_none() => component = Some(PathBuf::from(argument)),
            _ => return Err(format!("unexpected argument `{argument}`")),
        }
    }

    if let Some(manifest) = manifest {
        let config = ManifestConfig::from_file(&manifest, &options.env)
            .map_err(|error| format!("{error:#}"))?;
        component = component.or(config.component);
        options.env = config.options.env;
        options.providers = config.options.providers;
        options.allowed_hosts = config.options.allowed_hosts;
        let limits = config.options.limits;
        options.limits.memory = limits.memory;
        options.limits.request = limits.request;
        options.limits.concurrent_requests = limits.concurrent_requests;
        options.limits.max_body = limits.max_body;
    }
    if let Some(memory) = memory {
        options.limits.memory = memory;
    }
    if let Some(timeout) = request_timeout {
        options.limits.request = timeout;
    }
    if let Some(concurrency) = concurrency {
        options.limits.concurrent_requests = concurrency;
    }
    Ok(Arguments {
        component,
        listen,
        options,
    })
}

const NO_COMPONENT: &str = "provide a component path or set app.component in the manifest";

/// What `console` was asked for: where the command runs, and the command.
struct Command {
    arguments: Arguments,
    site: Option<String>,
    argv: Vec<String>,
}

fn parse_console(arguments: impl Iterator<Item = String>) -> Result<Command, String> {
    let mut options = Vec::new();
    let mut site = None;
    let mut arguments = arguments.into_iter();
    let mut argv = None;
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--" => {
                argv = Some(arguments.by_ref().collect::<Vec<_>>());
                break;
            }
            "--url" => site = Some(arguments.next().ok_or("`--url` needs a value")?),
            _ => options.push(argument),
        }
    }
    let argv = argv
        .filter(|argv| !argv.is_empty())
        .ok_or("name the command after `--`, as in `console -- route:list`")?;
    let arguments = parse(options.into_iter())?;
    if site.is_none() && arguments.component.is_none() {
        return Err(NO_COMPONENT.to_owned());
    }
    Ok(Command {
        arguments,
        site,
        argv,
    })
}

async fn run_console(command: Command) -> wasmtime::Result<console::Outcome> {
    match (command.site, command.arguments.component) {
        (Some(site), _) => {
            let key = console::signing_key(&command.arguments.options.env)?;
            console::run_at(&site, &key, &command.argv).await
        }
        (None, Some(component)) => {
            let host = Host::load(&component, command.arguments.options)?;
            console::run(&host, &command.argv).await
        }
        (None, None) => unreachable!("parse_console requires a component without `--url`"),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    // Failed requests and instances are logged at `error`; `RUST_LOG` sets another level.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    let mut given = std::env::args().skip(1).peekable();
    if given.peek().map(String::as_str) == Some("console") {
        let command = match parse_console(given.skip(1)) {
            Ok(command) => command,
            Err(problem) if problem.is_empty() => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            Err(problem) => {
                eprintln!("error: {problem}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        };
        return match run_console(command).await {
            Ok(outcome) => {
                print!("{}", outcome.stdout);
                eprint!("{}", outcome.stderr);
                // An exit code outside 0..=255 is reported as a failure.
                u8::try_from(outcome.exit_code).map_or(ExitCode::FAILURE, ExitCode::from)
            }
            Err(error) => {
                eprintln!("error: {error:#}");
                ExitCode::FAILURE
            }
        };
    }
    let arguments = match parse(given) {
        Ok(arguments) => arguments,
        Err(problem) if problem.is_empty() => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(problem) => {
            eprintln!("error: {problem}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    let Some(component) = arguments.component else {
        eprintln!("error: {NO_COMPONENT}\n\n{USAGE}");
        return ExitCode::from(2);
    };
    let served = async {
        let host = Host::load(&component, arguments.options)?;
        let listener = tokio::net::TcpListener::bind(arguments.listen).await?;
        eprintln!(
            "Serving {} on http://{}",
            component.display(),
            listener.local_addr()?
        );
        host.serve(listener, shutdown_signal()).await
    };
    match served.await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:?}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn explicit_arguments_override_the_manifest_regardless_of_order() {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/wasi-app/laravel.toml");
        let manifest = fixture.to_str().unwrap();
        let arguments = parse(
            [
                "--request-timeout",
                "3",
                "--env",
                "APP_KEY=test-key",
                "--env",
                "DATABASE_URL=test-url",
                "explicit.wasm",
                "--manifest",
                manifest,
                "--memory-limit",
                "64",
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .expect("fixture manifest loads");
        assert_eq!(
            arguments.component.as_deref(),
            Some(Path::new("explicit.wasm"))
        );
        assert_eq!(arguments.options.limits.memory, 64 * 1024 * 1024);
        assert_eq!(arguments.options.limits.request, Duration::from_secs(3));
        assert_eq!(arguments.options.limits.max_body, Some(98_304));
        assert!(
            arguments
                .options
                .env
                .contains(&("APP_KEY".into(), "test-key".into()))
        );
        assert!(
            arguments
                .options
                .env
                .contains(&("DATABASE_URL".into(), "test-url".into()))
        );
    }

    #[test]
    fn console_takes_the_command_after_the_options() {
        let command = parse_console(
            ["app.wasm", "--env", "APP_KEY=k", "--", "migrate", "--force"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(command.argv, ["migrate", "--force"]);
        assert_eq!(
            command.arguments.component.as_deref(),
            Some(Path::new("app.wasm"))
        );
        assert!(command.site.is_none());

        let remote = parse_console(
            [
                "--url",
                "http://127.0.0.1:3000",
                "--env",
                "APP_KEY=k",
                "--",
                "route:list",
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(remote.site.as_deref(), Some("http://127.0.0.1:3000"));

        let missing = |arguments: &[&str]| {
            parse_console(arguments.iter().map(|argument| (*argument).to_owned()))
                .err()
                .unwrap()
        };
        assert!(missing(&["app.wasm"]).contains("after `--`"));
        assert!(missing(&["app.wasm", "--"]).contains("after `--`"));
        assert!(missing(&["--", "route:list"]).contains("component path"));
    }
}
