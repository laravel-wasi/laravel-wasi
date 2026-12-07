//! CLI binary for `laravel-wasi-server`.

use wasmtime::Result;

fn main() -> Result<()> {
    let config = laravel_wasi_server::ServerConfig::from_args(std::env::args().skip(1))?;
    laravel_wasi_server::run(config)
}
