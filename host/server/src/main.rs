//! CLI binary for `laravel-wasi-server`.

use wasmtime::Result;

const USAGE: &str = "\
Usage: laravel-wasi-server [options] [module.wasm|module.cwasm]

High-throughput thread-pinned Wasmtime server (Mailbox v2 ABI) with optional
AOT .cwasm, TLS 1.2/1.3 + HTTP/2 + HTTP/3 (QUIC), SNI multi-tenancy, in-RAM
static assets, and Kubernetes /healthz + /metrics admin endpoints.

Options:
  --listen, --addr <addr>           Listen address [default: 127.0.0.1:18180]
  --threads <n|auto>                SO_REUSEPORT worker threads [default: auto]
  --instances-per-thread <n>        Max pooled Wasm instances per thread [default: 16]
  --max-instance-reuse-count <n>    Requests per instance before recycle (0 = unlimited) [default: 20000]
  --max-memory-mib <MiB>            Linear memory limit per instance [default: 256]
  --max-body-mib <MiB>              Max request body size [default: 4]
  --timeout-ms <ms>                 Guest execution timeout [default: 30000]
  --read-timeout-ms <ms>            Request read deadline [default: 15000]
  --idle-timeout-ms <ms>            Keep-alive idle timeout (0 disables) [default: 60000]
  --shutdown-timeout-ms <ms>        Graceful drain timeout [default: 10000]
  --admin-addr <addr>               Admin listener for /healthz, /livez, /readyz, /metrics
  --log-format <off|json>           Access log format [default: off]
  --assets-dir <dir>                Mount static assets at /
  --assets </prefix=dir>            Mount static assets at URL prefix (repeatable)
  --assets-cache-control <header>   Cache-Control header for static assets
  --env <KEY=VALUE>                 Guest environment variable (repeatable)
  --tenant <spec>                   Multi-tenant Host-routed module spec (repeatable)
  --precompile <out.cwasm>          Precompile module to .cwasm and exit
  --target <triple>                 Cross-compilation target triple for --precompile
  --epoch-path <prefix>             Enable epoch interruption only on matching path prefixes
  --no-epoch                        Disable epoch interruption globally
  --no-pooling                      Disable Wasmtime pooling allocator
  --tls-cert <pem>                  TLS certificate chain (enables HTTPS + HTTP/2)
  --tls-key <pem>                   TLS private key
  --tls-reload-secs <secs>          Poll interval for TLS cert/key hot-reload
  --compress                        Enable dynamic br/gzip response compression
  --http3                           Enable HTTP/3 over QUIC (requires TLS)
  --http3-alt-svc-port <port>       Public UDP port for Alt-Svc header
  -h, --help                        Show this help
  -V, --version                     Show version";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetaFlag {
    Help,
    Version,
}

fn takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "--listen"
            | "--addr"
            | "--threads"
            | "--instances-per-thread"
            | "--max-instance-reuse-count"
            | "--max-memory-mib"
            | "--max-body-mib"
            | "--timeout-ms"
            | "--read-timeout-ms"
            | "--idle-timeout-ms"
            | "--shutdown-timeout-ms"
            | "--admin-addr"
            | "--log-format"
            | "--tenant"
            | "--precompile"
            | "--target"
            | "--assets-dir"
            | "--assets"
            | "--assets-cache-control"
            | "--epoch-path"
            | "--env"
            | "--tls-cert"
            | "--tls-key"
            | "--tls-reload-secs"
            | "--http3-alt-svc-port"
    )
}

fn detect_meta_flag(args: &[String]) -> Option<MetaFlag> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => return Some(MetaFlag::Help),
            "-V" | "--version" => return Some(MetaFlag::Version),
            flag if takes_value(flag) => {
                let _ = iter.next();
            }
            _ => {}
        }
    }
    None
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match detect_meta_flag(&args) {
        Some(MetaFlag::Help) => {
            println!("{USAGE}");
            return Ok(());
        }
        Some(MetaFlag::Version) => {
            println!("laravel-wasi-server {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        None => {}
    }
    let config = laravel_wasi_server::ServerConfig::from_args(args)?;
    laravel_wasi_server::run(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn detects_help_and_version_standalone_and_after_options() {
        assert_eq!(detect_meta_flag(&args(&["--help"])), Some(MetaFlag::Help));
        assert_eq!(detect_meta_flag(&args(&["-h"])), Some(MetaFlag::Help));
        assert_eq!(
            detect_meta_flag(&args(&["--version"])),
            Some(MetaFlag::Version)
        );
        assert_eq!(detect_meta_flag(&args(&["-V"])), Some(MetaFlag::Version));
        assert_eq!(
            detect_meta_flag(&args(&["--listen", "127.0.0.1:18180", "--help"])),
            Some(MetaFlag::Help)
        );
        assert_eq!(
            detect_meta_flag(&args(&["--no-epoch", "--threads", "4", "--version"])),
            Some(MetaFlag::Version)
        );
    }

    #[test]
    fn ignores_help_and_version_when_consumed_as_option_values() {
        assert_eq!(
            detect_meta_flag(&args(&["--assets-cache-control", "--help", "app.wasm"])),
            None
        );
        assert_eq!(
            detect_meta_flag(&args(&["--env", "--version", "app.wasm"])),
            None
        );
        assert_eq!(detect_meta_flag(&args(&[])), None);
    }
}
