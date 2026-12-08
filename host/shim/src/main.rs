//! Binary entrypoint for `containerd-shim-laravel-v1`.

use containerd_shim_laravel::LaravelShim;
use containerd_shim_wasm::shim::{Cli as _, Config};

fn main() {
    LaravelShim::run(Config {
        default_log_level: "info".to_owned(),
        ..Config::default()
    });
}
