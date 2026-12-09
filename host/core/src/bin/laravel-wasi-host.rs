//! Serves a `wasi:http` (0.2 or 0.3) component with the `laravel-wasi` host, or runs one of its
//! application's console commands over the signed console bridge.

use std::env::VarError;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use laravel_wasi_host_core::{
    Host, ManifestConfig, Options, RemoteConsoleConfig, console, shutdown_signal,
};

const USAGE: &str = "\
Usage: laravel-wasi-host [component.wasm] [options]
       laravel-wasi-host console [component.wasm] [options] [--url <site>] -- <command> [arguments]

`console` runs one of the application's commands, such as `migrate --force`, `db:seed --force` or
`route:list`, in the component over its signed console bridge, and exits with the command's exit
code. The request is signed with the guest's `LARAVEL_WASI_INTERNAL_KEY` or `APP_KEY`. Without
`--url`, the component runs in this process; with it, the request goes to the component served at
that address, under `spin up` or `wasmtime serve` for instance.

Options:
  --manifest <path>             Load laravel.toml (may supply app.component)
  --listen <addr>               The address to listen on [default: 127.0.0.1:8000]
  --env <NAME[=value]>          A variable of the guest's environment, its value taken from this
                                process's environment when not given; may be repeated
  --network                     Let the guest reach any host, not only [outbound].allowed_hosts
  --memory-limit <MiB>          The most memory an instance may have [without manifest: 512]
  --request-timeout <seconds>   How long a request may take [default: 30]
  --idle-timeout <seconds>      How long an instance waits for its next request [default: 60]
  --requests-per-instance <n>     How many requests an instance answers [default: 1]
  --concurrent-per-instance <n>   Max concurrent WASI 0.3 requests per instance [default: 16]
  --concurrent-requests <n>       How many requests are answered at once [default: 64]
  --shutdown-timeout <seconds>  How long requests in flight get to finish on shutdown [default: 30]
  -h, --help                    Show this help
  -V, --version                 Show version

Options of `console`:
  --url <site>                  Send the command to the component served at an https:// address,
                                or a plain http:// one on loopback
  --allow-plaintext             Allow a plain http:// --url that isn't loopback, though anyone on
                                the network path can read the command and change its exit code";

const VERSION_MARKER: &str = "\0version";

/// Reads a variable of this process's environment.
type ReadEnv<'a> = &'a dyn Fn(&str) -> Result<String, VarError>;

struct Arguments {
    component: Option<PathBuf>,
    listen: SocketAddr,
    options: Options,
}

/// The options as given, before a manifest is read.
struct Given {
    component: Option<PathBuf>,
    manifest: Option<PathBuf>,
    listen: SocketAddr,
    options: Options,
    memory: Option<usize>,
    request_timeout: Option<Duration>,
    concurrency: Option<usize>,
}

fn parse(arguments: impl Iterator<Item = String>, read_env: ReadEnv) -> Result<Arguments, String> {
    given(arguments, read_env)?.resolve()
}

fn given(mut arguments: impl Iterator<Item = String>, read_env: ReadEnv) -> Result<Given, String> {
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
                let variable = match value.split_once('=') {
                    Some((name, value)) => (name.to_owned(), value.to_owned()),
                    None => {
                        let given = read_env(&value).map_err(|problem| match problem {
                            VarError::NotPresent => format!(
                                "`--env {value}` takes `{value}` from this process's environment, \
                                 where it isn't set: set it, or give `--env {value}=<value>`"
                            ),
                            VarError::NotUnicode(_) => {
                                format!("`{value}` in this process's environment isn't Unicode")
                            }
                        })?;
                        (value, given)
                    }
                };
                // The guest would read the first and `console` sign with the last.
                if options.env.iter().any(|(name, _)| *name == variable.0) {
                    return Err(format!("`--env {}` is given twice", variable.0));
                }
                options.env.push(variable);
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
            "--concurrent-per-instance" => {
                options.limits.concurrent_per_instance = count(value()?)?
            }
            "--concurrent-requests" => concurrency = Some(count(value()?)?),
            "--shutdown-timeout" => {
                options.limits.shutdown = Duration::from_secs(number(value()?)?)
            }
            "-h" | "--help" => return Err(String::new()),
            "-V" | "--version" => return Err(VERSION_MARKER.to_owned()),
            option if option.starts_with('-') => return Err(format!("unknown option `{option}`")),
            _ if component.is_none() => component = Some(PathBuf::from(argument)),
            _ => return Err(format!("unexpected argument `{argument}`")),
        }
    }
    Ok(Given {
        component,
        manifest,
        listen,
        options,
        memory,
        request_timeout,
        concurrency,
    })
}

impl Given {
    /// With the manifest resolved in full, as serving the component needs.
    fn resolve(self) -> Result<Arguments, String> {
        let Self {
            mut component,
            manifest,
            listen,
            mut options,
            memory,
            request_timeout,
            concurrency,
        } = self;
        if let Some(manifest) = manifest {
            let config = ManifestConfig::from_file(&manifest, &options.env)
                .map_err(|error| format!("{error:#}"))?;
            component = component.or(config.component);
            options.env = config.options.env;
            options.providers = config.options.providers;
            options.allowed_hosts = config.options.allowed_hosts;
            options.assets_dir = config.options.assets_dir;
            options.triggers = config.options.triggers;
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

    /// With only what sending a command to a component served elsewhere needs from the manifest:
    /// the guest's key variables and the request limit, so a binding only the serving host needs
    /// can't fail it. What only a host that runs the component uses is refused, not dropped.
    fn resolve_remote(self, read_env: ReadEnv) -> Result<Arguments, String> {
        let unused = [
            (self.component.is_some(), "a component path"),
            (self.options.network, "`--network`"),
            (self.memory.is_some(), "`--memory-limit`"),
            (self.concurrency.is_some(), "`--concurrent-requests`"),
        ];
        if let Some((_, what)) = unused.iter().find(|(given, _)| *given) {
            return Err(format!(
                "{what} has no effect with `--url`: the command runs in the component served there, \
                 under that host's settings"
            ));
        }
        let mut options = self.options;
        if let Some(manifest) = self.manifest {
            let config = RemoteConsoleConfig::from_file(&manifest, &options.env, read_env)
                .map_err(|error| format!("{error:#}"))?;
            options.env = config.env;
            options.limits.request = config.request;
        }
        if let Some(timeout) = self.request_timeout {
            options.limits.request = timeout;
        }
        Ok(Arguments {
            component: self.component,
            listen: self.listen,
            options,
        })
    }
}

const NO_COMPONENT: &str = "provide a component path or set app.component in the manifest";

/// What `console` was asked for: where the command runs, and the command.
struct Command {
    arguments: Arguments,
    site: Option<String>,
    allow_plaintext: bool,
    argv: Vec<String>,
}

fn parse_console(
    arguments: impl Iterator<Item = String>,
    read_env: ReadEnv,
) -> Result<Command, String> {
    let mut options = Vec::new();
    let mut site = None;
    let mut allow_plaintext = false;
    let mut arguments = arguments.into_iter();
    let mut argv = None;
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--" => {
                argv = Some(arguments.by_ref().collect::<Vec<_>>());
                break;
            }
            "--url" if site.is_some() => return Err("`--url` is given twice".to_owned()),
            "--url" => site = Some(arguments.next().ok_or("`--url` needs a value")?),
            "--allow-plaintext" => allow_plaintext = true,
            // Only before `--`: after it, `--help` / `--version` belong to the command.
            "-h" | "--help" => return Err(String::new()),
            "-V" | "--version" => return Err(VERSION_MARKER.to_owned()),
            _ => options.push(argument),
        }
    }
    let argv = argv
        .filter(|argv| !argv.is_empty())
        .ok_or("name the command after `--`, as in `console -- route:list`")?;
    if allow_plaintext && site.is_none() {
        return Err(
            "`--allow-plaintext` is for a plain http:// `--url`, and there is no `--url`"
                .to_owned(),
        );
    }
    let given = given(options.into_iter(), read_env)?;
    let arguments = if site.is_some() {
        given.resolve_remote(read_env)?
    } else {
        given.resolve()?
    };
    if site.is_none() && arguments.component.is_none() {
        return Err(NO_COMPONENT.to_owned());
    }
    Ok(Command {
        arguments,
        site,
        allow_plaintext,
        argv,
    })
}

async fn run_console(command: Command) -> wasmtime::Result<console::Outcome> {
    match (command.site, command.arguments.component) {
        (Some(site), _) => {
            let options = command.arguments.options;
            let key = console::signing_key(&options.env)?;
            console::run_at(
                &site,
                &key,
                &command.argv,
                options.limits.request,
                command.allow_plaintext,
            )
            .await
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
    let read_env = |name: &str| std::env::var(name);
    let mut given = std::env::args().skip(1).peekable();
    if given.peek().map(String::as_str) == Some("console") {
        let command = match parse_console(given.skip(1), &read_env) {
            Ok(command) => command,
            Err(problem) if problem.is_empty() => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            Err(problem) if problem == VERSION_MARKER => {
                println!("laravel-wasi-host {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            Err(problem) => {
                eprintln!("error: {problem}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        };
        return match run_console(command).await {
            Ok(outcome) => {
                // A reader that has gone, as in `console -- route:list | head -1`, is no failure of
                // the command: `print!` would panic on it.
                let _ = std::io::stdout().write_all(outcome.stdout.as_bytes());
                let _ = std::io::stderr().write_all(outcome.stderr.as_bytes());
                // An exit code outside 0..=255 is reported as a failure.
                u8::try_from(outcome.exit_code).map_or(ExitCode::FAILURE, ExitCode::from)
            }
            Err(error) => {
                eprintln!("error: {error:#}");
                ExitCode::FAILURE
            }
        };
    }
    let arguments = match parse(given, &read_env) {
        Ok(arguments) => arguments,
        Err(problem) if problem.is_empty() => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(problem) if problem == VERSION_MARKER => {
            println!("laravel-wasi-host {}", env!("CARGO_PKG_VERSION"));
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

    const APP_KEY: &str = "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    fn fixture() -> String {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/wasi-app/laravel.toml")
            .to_str()
            .unwrap()
            .to_owned()
    }

    fn strings(arguments: &[&str]) -> impl Iterator<Item = String> {
        arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn no_env(name: &str) -> Result<String, VarError> {
        panic!("unexpected environment lookup: {name}")
    }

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
            &no_env,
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
    fn the_manifest_s_assets_directory_is_served_beside_it() {
        let dir = std::env::temp_dir().join(format!(
            "laravel-wasi-host-assets-dir-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join("laravel.toml");
        std::fs::write(
            &manifest,
            "[app]\nname = 'assets'\nassets_dir = 'public/build'\n",
        )
        .unwrap();
        let arguments = parse(
            strings(&["app.wasm", "--manifest", manifest.to_str().unwrap()]),
            &no_env,
        )
        .unwrap();
        assert_eq!(arguments.options.assets_dir, Some(dir.join("public/build")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn console_takes_the_command_after_the_options() {
        let command = parse_console(
            ["app.wasm", "--env", "APP_KEY=k", "--", "migrate", "--force"]
                .into_iter()
                .map(str::to_owned),
            &no_env,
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
            &no_env,
        )
        .unwrap();
        assert_eq!(remote.site.as_deref(), Some("http://127.0.0.1:3000"));

        let missing = |arguments: &[&str]| {
            parse_console(
                arguments.iter().map(|argument| (*argument).to_owned()),
                &no_env,
            )
            .err()
            .unwrap()
        };
        assert!(missing(&["app.wasm"]).contains("after `--`"));
        assert!(missing(&["app.wasm", "--"]).contains("after `--`"));
        assert!(missing(&["--", "route:list"]).contains("component path"));
    }

    #[test]
    fn console_help_is_usage_before_the_command_and_the_command_s_after_it() {
        for arguments in [
            &["--help"][..],
            &["-h"],
            &["app.wasm", "--help", "--", "migrate"],
        ] {
            assert_eq!(
                parse_console(strings(arguments), &no_env).err().as_deref(),
                Some("")
            );
        }
        let command =
            parse_console(strings(&["app.wasm", "--", "migrate", "--help"]), &no_env).unwrap();
        assert_eq!(command.argv, ["migrate", "--help"]);
    }

    #[test]
    fn a_remote_command_needs_only_the_key_from_the_manifest() {
        let fixture = fixture();
        // The fixture's database variable, which only the serving host needs, is unset.
        let read_env = |name: &str| match name {
            "APP_KEY" => Ok(APP_KEY.to_owned()),
            "LARAVEL_WASI_FIXTURE_DATABASE_URL" => Err(VarError::NotPresent),
            _ => panic!("unexpected environment lookup: {name}"),
        };
        let remote = |arguments: &[&str]| {
            let mut given = vec!["--url", "https://app.example.com", "--manifest", &fixture];
            given.extend_from_slice(arguments);
            parse_console(strings(&given), &read_env)
        };
        let command = remote(&["--", "migrate", "--force"]).unwrap();
        assert_eq!(
            hex::encode(console::signing_key(&command.arguments.options.env).unwrap()),
            "c189962444f792d3db330a99e51a0e3934f5f7a53097ec1538aa16410a033365"
        );
        assert_eq!(
            command.arguments.options.limits.request,
            Duration::from_secs(30)
        );
        // No provider, such as the fixture's disks, was set up for it.
        let providers = format!("{:?}", command.arguments.options.providers);
        assert!(!providers.contains("uploads"), "{providers}");

        // `--env` and `--request-timeout` still come first.
        let command = remote(&[
            "--env",
            "APP_KEY=another-key",
            "--request-timeout",
            "600",
            "--",
            "migrate",
        ])
        .unwrap();
        assert_eq!(
            command.arguments.options.env,
            [("APP_KEY".to_owned(), "another-key".to_owned())]
        );
        assert_eq!(
            command.arguments.options.limits.request,
            Duration::from_secs(600)
        );
    }

    #[test]
    fn console_refuses_options_that_would_have_no_effect() {
        let refused = |arguments: &[&str]| {
            parse_console(
                arguments.iter().map(|argument| (*argument).to_owned()),
                &no_env,
            )
            .err()
            .unwrap()
        };
        let remote = |extra: &[&str]| {
            let mut arguments = vec!["--url", "https://app.example.com", "--env", "APP_KEY=k"];
            arguments.extend(extra);
            arguments.extend(["--", "route:list"]);
            refused(&arguments)
        };
        assert!(remote(&["app.wasm"]).contains("a component path has no effect"));
        assert!(remote(&["--memory-limit", "64"]).contains("`--memory-limit` has no effect"));
        assert!(remote(&["--concurrent-requests", "2"]).contains("`--concurrent-requests`"));
        assert!(remote(&["--network"]).contains("`--network` has no effect"));
        assert!(remote(&["--url", "https://other.example.com"]).contains("`--url` is given twice"));
        assert!(
            refused(&["app.wasm", "--allow-plaintext", "--", "route:list"])
                .contains("there is no `--url`")
        );
        assert!(
            refused(&[
                "app.wasm",
                "--env",
                "APP_KEY=a",
                "--env",
                "APP_KEY=b",
                "--",
                "route:list"
            ])
            .contains("`--env APP_KEY` is given twice")
        );
    }

    #[test]
    fn env_without_a_value_takes_it_from_this_process() {
        let read_env = |name: &str| match name {
            "APP_KEY" => Ok(APP_KEY.to_owned()),
            _ => Err(VarError::NotPresent),
        };
        let arguments = parse(strings(&["--env", "APP_KEY", "--env", "A=b=c"]), &read_env).unwrap();
        assert_eq!(
            arguments.options.env,
            [
                ("APP_KEY".to_owned(), APP_KEY.to_owned()),
                ("A".to_owned(), "b=c".to_owned())
            ]
        );
        let unset = parse(strings(&["--env", "UNSET"]), &read_env)
            .err()
            .unwrap();
        assert!(
            unset.contains("`UNSET`") && unset.contains("isn't set"),
            "{unset}"
        );
    }

    #[test]
    fn version_flag_works_standalone_after_options_and_respects_console_separator() {
        assert_eq!(
            parse(strings(&["--version"]), &no_env).err().as_deref(),
            Some(VERSION_MARKER)
        );
        assert_eq!(
            parse(strings(&["-V"]), &no_env).err().as_deref(),
            Some(VERSION_MARKER)
        );
        assert_eq!(
            parse(
                strings(&["--manifest", "laravel.toml", "--version"]),
                &no_env
            )
            .err()
            .as_deref(),
            Some(VERSION_MARKER)
        );
        assert_eq!(
            parse(strings(&["--listen", "127.0.0.1:8000", "-V"]), &no_env)
                .err()
                .as_deref(),
            Some(VERSION_MARKER)
        );
        assert_eq!(
            parse_console(
                strings(&["--url", "https://example.test", "--version"]),
                &no_env
            )
            .err()
            .as_deref(),
            Some(VERSION_MARKER)
        );
        let after = parse_console(
            strings(&["app.wasm", "--", "route:list", "--version"]),
            &no_env,
        )
        .unwrap();
        assert_eq!(after.argv, ["route:list", "--version"]);
    }
}
