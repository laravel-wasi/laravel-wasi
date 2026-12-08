//! WASI Preview 3 (`wasi:http/handler@0.3`) entrypoint for `starter/`.
//!
//! Runs natively on `laravel-wasi-host` (Wasmtime 51+ WASI 0.3) and Spin 4.3+ (`spin-p3`).

laravel_wasi_p3::export!(laravel::__wasi::router(app::app::configure()));
