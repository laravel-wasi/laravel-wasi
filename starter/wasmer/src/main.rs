//! Wasmer / Wasmer Edge WCGI (`wasm32-wasip1`) entrypoint for `starter/`.

use std::process::ExitCode;

#[cfg(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1"))]
fn main() -> ExitCode {
    laravel_wasi_wcgi::run(
        || laravel::__wasi::router(app::app::configure()),
        laravel::__wasi::connect,
    )
}

#[cfg(not(all(target_arch = "wasm32", target_os = "wasi", target_env = "p1")))]
fn main() -> ExitCode {
    eprintln!(
        "laravel-wasi-starter-wasmer is a WCGI binary; build it with `--target wasm32-wasip1`."
    );
    ExitCode::FAILURE
}
