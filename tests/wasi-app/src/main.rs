//! The application `scripts/test-wasi-app.sh` serves: a route for each thing the WASI entry has to
//! get right.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::foundation::ApplicationBuilder;
use laravel::http::{Request, Streamed};
use laravel::routing::Router;

/// How many times the application was configured in this instance.
static BOOTS: AtomicUsize = AtomicUsize::new(0);
/// How many requests this instance has answered.
static REQUESTS: AtomicUsize = AtomicUsize::new(0);

fn configure() -> ApplicationBuilder {
    BOOTS.fetch_add(1, Ordering::SeqCst);
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/", || async { "Hello from Laravel on WASI" });
                route.get("/instance", || async {
                    let requests = REQUESTS.fetch_add(1, Ordering::SeqCst) + 1;
                    format!("boots={} requests={requests}", BOOTS.load(Ordering::SeqCst))
                });
                route.post("/echo", |body: String| async move { body });
                route.get("/client", |request: Request| async move {
                    format!(
                        "ip={} secure={} url={} forwarded={}",
                        request.ip(),
                        request.is_secure(),
                        request.full_url(),
                        request.header("spin-client-addr").is_some(),
                    )
                });
                route.get("/sleep", || async {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    "slept"
                });
                // Each chunk waits on a Tokio timer after the handler has returned.
                route.get("/stream", || async {
                    Streamed::channel(|sender| async move {
                        for chunk in 0..4 {
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            sender.send(format!("chunk {chunk}\n")).await?;
                        }
                        Ok(())
                    })
                });
            });
        })
}

laravel::main!(configure());
