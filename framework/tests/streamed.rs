use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::BodyExt;
use laravel::Application;
use laravel::config::Env;
use laravel::http::{JsonStream, Streamed};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use serde::{Serialize, Serializer};
use tower::ServiceExt;

static STOPPED: AtomicBool = AtomicBool::new(false);
static ABANDONED_PRODUCER_RAN: AtomicBool = AtomicBool::new(false);

struct Unserializable;

impl Serialize for Unserializable {
    fn serialize<S: Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom("not today"))
    }
}

fn app(reported: Arc<Mutex<Vec<String>>>) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/tokens", || async {
                    Streamed::new(laravel::stream::iter(["Hello", ", ", "world"]))
                });
                route.get("/produced", || async {
                    Streamed::channel(|sender| async move {
                        for word in ["one", "two"] {
                            sender.send(format!("{word}\n")).await?;
                        }
                        sender.send(laravel::url::to("/done")).await?;
                        Ok(())
                    })
                    .content_type("text/markdown")
                });
                route.get("/failing", || async {
                    Streamed::channel(|sender| async move {
                        sender.send("partial").await?;
                        Err(laravel::abort_with(500, "the model went away"))
                    })
                });
                route.get("/panicking", || async {
                    Streamed::channel(|sender| async move {
                        sender.send("partial").await?;
                        panic!("the model's reply was malformed");
                    })
                });
                route.get("/endless", || async {
                    Streamed::channel(|sender| async move {
                        loop {
                            if let Err(error) = sender.send("tick").await {
                                STOPPED.store(true, Ordering::SeqCst);
                                return Err(error);
                            }
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    })
                });
                route.get("/abandoned", || async {
                    let streamed = Streamed::channel(|_| async {
                        ABANDONED_PRODUCER_RAN.store(true, Ordering::SeqCst);
                        Ok(())
                    });
                    drop(streamed);
                    "not streamed"
                });
                route.get("/users", || async {
                    JsonStream::new(laravel::stream::iter([
                        serde_json::json!({ "name": "Taylor" }),
                        serde_json::json!({ "name": "Abigail" }),
                    ]))
                    .key("users")
                });
                route.get("/numbers", || async {
                    JsonStream::new(laravel::stream::iter([1, 2, 3]))
                });
                route.get("/nothing", || async { JsonStream::new(laravel::stream::empty::<u8>()) });
                route.get("/failing-rows", || async {
                    JsonStream::try_new(laravel::stream::iter([
                        Ok(1),
                        Err(laravel::abort_with(500, "the connection dropped")),
                        Ok(3),
                    ]))
                });
                route.get("/rows", || async {
                    JsonStream::try_new(laravel::stream::iter([Ok::<_, laravel::Error>(1), Ok(2)])).key("rows")
                });
                route.get("/failing-export", || async {
                    laravel::http::Download::try_stream(
                        "users.csv",
                        laravel::stream::iter([
                            Ok("name\n"),
                            Err(laravel::abort_with(500, "the export failed")),
                            Ok("Taylor\n"),
                        ]),
                    )
                });
                route.get("/broken-json", || async {
                    JsonStream::new(laravel::stream::iter([None, Some(Unserializable)]))
                });
            });
        })
        .with_errors(move |errors, _| {
            errors.report_all(move |error| reported.lock().unwrap().push(error.to_string()));
        })
        .create()
}

async fn body_of(app: Application, uri: &str) -> Result<String, String> {
    let request = http::Request::get(uri)
        .header("host", "localhost")
        .body(laravel::axum::body::Body::empty())
        .unwrap();
    let response = app.into_router().oneshot(request).await.unwrap();
    match response.into_body().collect().await {
        Ok(body) => Ok(String::from_utf8(body.to_bytes().to_vec()).unwrap()),
        Err(error) => Err(error.to_string()),
    }
}

#[tokio::test]
async fn streams_are_sent_unbuffered() {
    app(Arc::default())
        .get("/api/tokens")
        .await
        .assert_ok()
        .assert_header("content-type", "text/plain; charset=utf-8")
        .assert_header("x-accel-buffering", "no")
        .assert_see("Hello, world");
}

#[tokio::test]
async fn producers_send_chunks_in_the_requests_context() {
    let response = app(Arc::default()).get("/api/produced").await;

    response.assert_ok().assert_header("content-type", "text/markdown");
    assert_eq!(response.text(), "one\ntwo\nhttp://localhost/done");
}

#[tokio::test]
async fn a_panicking_producer_is_reported_and_cuts_the_response_short() {
    let reported = Arc::default();

    let body = body_of(app(Arc::clone(&reported)), "/api/panicking").await;

    assert!(body.is_err(), "the client can tell: {body:?}");
    let reported = reported.lock().unwrap();
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert!(reported[0].contains("the model's reply was malformed"), "{reported:?}");
}

#[tokio::test]
async fn producers_stop_when_the_client_goes() {
    let reported = Arc::default();
    let request = http::Request::get("/api/endless")
        .header("host", "localhost")
        .body(laravel::axum::body::Body::empty())
        .unwrap();
    let response = app(Arc::clone(&reported)).into_router().oneshot(request).await.unwrap();

    let mut body = response.into_body();
    body.frame().await.unwrap().unwrap();
    drop(body);

    tokio::time::timeout(Duration::from_secs(5), async {
        while !STOPPED.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the producer stops");
    assert!(reported.lock().unwrap().is_empty(), "a client leaving isn't a failure");
}

#[tokio::test]
async fn producers_of_responses_that_are_not_returned_never_run() {
    app(Arc::default())
        .get("/api/abandoned")
        .await
        .assert_see("not streamed");
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(!ABANDONED_PRODUCER_RAN.load(Ordering::SeqCst));
}

#[tokio::test]
async fn json_streams_are_arrays_of_their_items() {
    let app = app(Arc::default());

    app.get("/api/users")
        .await
        .assert_ok()
        .assert_header("content-type", "application/json")
        .assert_json(serde_json::json!({ "users": [{ "name": "Taylor" }, { "name": "Abigail" }] }));
    app.get("/api/numbers").await.assert_json(serde_json::json!([1, 2, 3]));
    app.get("/api/nothing").await.assert_json(serde_json::json!([]));
    app.get("/api/rows")
        .await
        .assert_exact_json(serde_json::json!({ "rows": [1, 2] }));
}

#[tokio::test]
async fn an_item_that_cant_be_serialized_breaks_the_json_stream() {
    let reported = Arc::default();

    let body = body_of(app(Arc::clone(&reported)), "/api/broken-json").await;

    assert!(body.is_err(), "{body:?}");
    let reported = reported.lock().unwrap();
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert!(reported[0].contains("not today"), "{reported:?}");
}

#[tokio::test]
async fn a_failing_producer_or_stream_is_reported_and_cuts_the_response_short() {
    for (uri, message) in [
        ("/api/failing", "the model went away"),
        ("/api/failing-rows", "the connection dropped"),
        ("/api/failing-export", "the export failed"),
    ] {
        let reported = Arc::default();

        let body = body_of(app(Arc::clone(&reported)), uri).await;

        assert!(body.is_err(), "the client can tell {uri} failed: {body:?}");
        assert_eq!(*reported.lock().unwrap(), [message]);
    }
}
