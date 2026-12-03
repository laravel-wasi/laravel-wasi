//! Serves a `wasi:http` component with the laravel-wasi host. The `laravel-wasi` command line (task
//! E5) will wrap this; until then it is how the host is run.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use laravel_wasi_host_core::{Host, Options, shutdown_signal};

const USAGE: &str = "\
Usage: laravel-wasi-host <component.wasm> [options]

Options:
  --listen <addr>               The address to listen on [default: 127.0.0.1:8000]
  --env <NAME=value>            A variable of the guest's environment; may be repeated
  --network                     Let the guest open sockets and resolve names
  --memory-limit <MiB>          The most memory an instance may have [default: 512]
  --request-timeout <seconds>   How long a request may take [default: 30]
  --idle-timeout <seconds>      How long an instance waits for its next request [default: 60]
  --requests-per-instance <n>   How many requests an instance answers [default: 1]
  --concurrent-requests <n>     How many requests are answered at once [default: 64]
  --shutdown-timeout <seconds>  How long requests in flight get to finish on shutdown [default: 30]";

struct Arguments {
    component: String,
    listen: SocketAddr,
    options: Options,
}

fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Arguments, String> {
    let mut component = None;
    let mut listen = SocketAddr::from(([127, 0, 0, 1], 8000));
    let mut options = Options::default();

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
                options.limits.memory = count(value()?)?.saturating_mul(1024 * 1024)
            }
            "--request-timeout" => options.limits.request = Duration::from_secs(number(value()?)?),
            "--idle-timeout" => options.limits.idle = Duration::from_secs(number(value()?)?),
            "--requests-per-instance" => options.limits.requests_per_instance = count(value()?)?,
            "--concurrent-requests" => options.limits.concurrent_requests = count(value()?)?,
            "--shutdown-timeout" => {
                options.limits.shutdown = Duration::from_secs(number(value()?)?)
            }
            "-h" | "--help" => return Err(String::new()),
            option if option.starts_with('-') => return Err(format!("unknown option `{option}`")),
            _ if component.is_none() => component = Some(argument),
            _ => return Err(format!("unexpected argument `{argument}`")),
        }
    }

    Ok(Arguments {
        component: component.ok_or("which component?")?,
        listen,
        options,
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    let arguments = match parse(std::env::args().skip(1)) {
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

    let served = async {
        let host = Host::load(&arguments.component, arguments.options)?;
        let listener = tokio::net::TcpListener::bind(arguments.listen).await?;
        eprintln!(
            "Serving {} on http://{}",
            arguments.component,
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
