//! CLI binary for `laravel-wasi-ultra-host`.

use wasmtime::Result;

fn main() -> Result<()> {
    let config = laravel_wasi_ultra_host::UltraConfig::from_args(std::env::args().skip(1))?;
    laravel_wasi_ultra_host::run(config)
}
