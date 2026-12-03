#![cfg(feature = "inertia")]

use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use http_body_util::BodyExt;
use laravel::Application;
use laravel::axum::body::Body;
use laravel::axum::response::sse::{Event, Sse};
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::inertia;
use laravel::routing::Router;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tower::ServiceExt;

const PATIENCE: Duration = Duration::from_secs(2);

type Chunks = Arc<Mutex<Option<mpsc::UnboundedReceiver<&'static str>>>>;

fn stream_of(chunks: &Chunks) -> impl Stream<Item = &'static str> + use<> {
    let receiver = chunks.lock().unwrap().take().expect("one request per test");

    futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (chunk, receiver))
    })
}

struct HandleInertiaRequests;

impl inertia::Middleware for HandleInertiaRequests {}

async fn app() -> (laravel::axum::Router, mpsc::UnboundedSender<&'static str>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let chunks: Chunks = Arc::new(Mutex::new(Some(receiver)));

    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(move |routing, _| {
            routing.web(move |route: &mut Router| {
                let streamed = Arc::clone(&chunks);
                route.get("/stream", move || async move {
                    Body::from_stream(stream_of(&streamed).map(|chunk| Ok::<_, Infallible>(Bytes::from(chunk))))
                });

                let events = Arc::clone(&chunks);
                route.get("/events", move || async move {
                    Sse::new(stream_of(&events).map(|chunk| Ok::<_, Infallible>(Event::default().data(chunk))))
                });
            });
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(HandleInertiaRequests));
            });
        })
        .create();

    app.boot().await.expect("the application should boot");

    (app.into_router(), sender)
}

fn get(uri: &str) -> http::Request<Body> {
    http::Request::get(uri)
        .header("host", "localhost")
        .body(Body::empty())
        .unwrap()
}

async fn next_chunk(body: &mut Body) -> String {
    let frame = timeout(PATIENCE, body.frame())
        .await
        .expect("the chunk should arrive before the stream ends")
        .expect("the body should have another frame")
        .expect("the frame should be read");

    String::from_utf8(frame.into_data().expect("a data frame").to_vec()).unwrap()
}

#[tokio::test]
async fn streamed_responses_arrive_as_they_are_produced() {
    let (router, sender) = app().await;

    let response = timeout(PATIENCE, router.oneshot(get("/stream")))
        .await
        .expect("the response should start before the stream ends")
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(
        response.headers().contains_key("set-cookie"),
        "the web group still sets its cookies"
    );

    let mut body = response.into_body();

    sender.send("first").unwrap();
    assert_eq!(next_chunk(&mut body).await, "first");

    sender.send("second").unwrap();
    assert_eq!(next_chunk(&mut body).await, "second");
}

#[tokio::test]
async fn event_streams_arrive_as_they_are_produced() {
    let (router, sender) = app().await;

    let response = timeout(PATIENCE, router.oneshot(get("/events")))
        .await
        .expect("the response should start before the stream ends")
        .unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");

    let mut body = response.into_body();

    sender.send("hello").unwrap();
    assert_eq!(next_chunk(&mut body).await, "data: hello\n\n");
}
