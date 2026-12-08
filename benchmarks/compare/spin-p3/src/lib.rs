//! WASI Preview 3 (`wasi:http/handler@0.3`) entrypoint for `benchmarks/compare`, running on
//! `laravel-wasi-host` (Wasmtime 51+) and Spin 4.3+ with instance reuse.

laravel_wasi_p3::export!(laravel::__wasi::router(compare_app::configure()));
