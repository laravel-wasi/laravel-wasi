pub mod app;
pub mod console;
pub mod http;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub mod models;
pub mod routes;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub mod seeders;
#[cfg(not(target_arch = "wasm32"))]
pub mod testing;
