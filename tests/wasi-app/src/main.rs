//! The application `scripts/test-wasi-app.sh` and `scripts/test-workers-app.sh` serve: a route for
//! each thing an entry has to get right. `tests/workers-app` builds this file as a Worker.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::http::{Request, Streamed};
use laravel::routing::Router;

/// How many times the application was configured in this instance.
static BOOTS: AtomicUsize = AtomicUsize::new(0);
/// How many requests this instance has answered.
static REQUESTS: AtomicUsize = AtomicUsize::new(0);
/// Whether the task `/detached` left behind ran to its end.
static DETACHED: AtomicBool = AtomicBool::new(false);

fn configure() -> ApplicationBuilder {
    BOOTS.fetch_add(1, Ordering::SeqCst);
    Application::configure().with_routing(|routing, _| {
        routing.api(|route: &mut Router| {
            route.get("/", || async { "Hello from Laravel" });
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
                laravel::task::sleep(Duration::from_millis(100)).await;
                "slept"
            });
            route.get("/name", || async { laravel::config().app.name.clone() });
            // The task is still asleep when the response is sent.
            route.get("/detached", || async {
                drop(laravel::task::spawn(async {
                    laravel::task::sleep(Duration::from_millis(500)).await;
                    DETACHED.store(true, Ordering::SeqCst);
                }));
                "detached"
            });
            route.get("/detached/done", || async {
                DETACHED.load(Ordering::SeqCst).to_string()
            });
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            route.get("/binding", binding);
            // No server answers at this address, so the client fails to connect.
            route.get("/fetch", || async {
                match laravel::http::client::get("http://127.0.0.1:9/").await {
                    Ok(response) => format!("status={}", response.status()),
                    Err(_) => "no connection".to_owned(),
                }
            });
            // Each chunk waits on a timer after the handler has returned.
            route.get("/stream", || async {
                Streamed::channel(|sender| async move {
                    for chunk in 0..4 {
                        laravel::task::sleep(Duration::from_millis(200)).await;
                        sender.send(format!("chunk {chunk}\n")).await?;
                    }
                    Ok(())
                })
            });
        });
    })
}

/// Writes to a KV namespace and reads it back. A call to a binding is a JavaScript promise, which
/// isn't `Send`, and a handler's future has to be: `SendFuture` is what makes the two meet.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
async fn binding(request: Request) -> String {
    use worker::send::{SendFuture, SendWrapper};

    let Some(env) = request.extension::<SendWrapper<worker::Env>>() else {
        return "the request carries no bindings".to_owned();
    };
    let env = SendWrapper::new((**env).clone());
    SendFuture::new(async move {
        let store = env.kv("KV")?;
        store.put("greeting", "stored in KV")?.execute().await?;
        Ok(store.get("greeting").text().await?.unwrap_or_default())
    })
    .await
    .unwrap_or_else(|error: worker::Error| error.to_string())
}

laravel::main!(configure());
