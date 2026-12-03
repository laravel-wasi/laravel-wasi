use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::container::Inject;
use laravel::event::{self, Event};
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use tokio::sync::{Barrier, Notify};

struct OrderPlaced {
    id: u64,
}
struct OrderCancelled;
struct OtherEvent;

#[derive(Default)]
struct Receipts(Mutex<Vec<u64>>, Notify);

async fn receipt(event: Event<OrderPlaced>, receipts: Inject<Receipts>) {
    receipts.0.lock().unwrap().push(event.id);
    receipts.1.notify_one();
}

async fn place_order() -> laravel::Result<&'static str> {
    event::dispatch(OrderPlaced { id: 42 }).await?;
    Ok("placed")
}

async fn background_order() -> laravel::Result<&'static str> {
    event::dispatch_background(OrderPlaced { id: 21 })?;
    Ok("scheduled")
}

#[derive(clap::Parser)]
#[command(name = "place-order")]
struct PlaceOrder;

#[laravel::console::command]
impl PlaceOrder {
    async fn handle(self) -> laravel::Result<()> {
        event::dispatch(OrderPlaced { id: 7 }).await?;
        Ok(())
    }
}

fn application() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_services(|services| {
            services.instance(Receipts::default());
        })
        .with_events(|events, _| {
            events.listen(receipt);
        })
        .with_routing(|routing, _| {
            routing.routes(|routes| {
                routes.post("/orders", place_order);
                routes.post("/background-orders", background_order);
            });
        })
        .with_commands(|commands, _| {
            commands.add::<PlaceOrder>();
        })
        .create()
}

#[tokio::test]
async fn fake_records_http_commands_and_scopes_without_running_listeners() {
    let app = application();
    app.scope(async || {
        let events = event::fake();
        events.assert_nothing_dispatched();
        app.post("/orders").await.assert_ok();
        app.command("place-order").await.assert_successful();
        app.scope(async || event::dispatch(OrderPlaced { id: 13 }).await)
            .await
            .unwrap();
        event::dispatch(OtherEvent).await.unwrap();

        events
            .assert_dispatched::<OrderPlaced>()
            .assert_dispatched_where::<OrderPlaced>(|event| event.id == 42)
            .assert_dispatched_times::<OrderPlaced>(3)
            .assert_not_dispatched::<OrderCancelled>()
            .assert_dispatched::<OtherEvent>();
        let ids: Vec<_> = events
            .dispatched::<OrderPlaced>()
            .iter()
            .map(|event| event.id)
            .collect();
        assert_eq!(ids, [42, 7, 13]);
        assert!(app.resolve::<Receipts>().await.0.lock().unwrap().is_empty());
    })
    .await;
    app.post("/orders").await.assert_ok();
    assert_eq!(*app.resolve::<Receipts>().await.0.lock().unwrap(), [42]);
}

#[tokio::test]
async fn selection_adds_exact_types_and_does_not_record_or_suppress_other_events() {
    let app = application();
    app.scope(async || {
        let events = event::fake().only::<OrderCancelled>().only::<OtherEvent>();
        app.post("/orders").await.assert_ok();
        events
            .assert_nothing_dispatched()
            .assert_not_dispatched::<OrderPlaced>();
        event::dispatch(OrderCancelled).await.unwrap();
        event::dispatch(OtherEvent).await.unwrap();
        events
            .assert_dispatched_times::<OrderCancelled>(1)
            .assert_dispatched_times::<OtherEvent>(1);
        assert_eq!(*app.resolve::<Receipts>().await.0.lock().unwrap(), [42]);
    })
    .await;
}

#[tokio::test]
async fn excepted_types_run_their_listeners_while_others_are_faked() {
    let app = application();
    app.scope(async || {
        let events = event::fake().except::<OrderPlaced>();
        app.post("/orders").await.assert_ok();
        event::dispatch(OrderCancelled).await.unwrap();

        events
            .assert_not_dispatched::<OrderPlaced>()
            .assert_dispatched_times::<OrderCancelled>(1);
        assert_eq!(*app.resolve::<Receipts>().await.0.lock().unwrap(), [42]);
    })
    .await;
}

#[tokio::test]
async fn nested_fakes_have_fresh_recordings_and_restore_the_enclosing_fake() {
    let app = application();
    app.scope(async || {
        event::dispatch(OrderPlaced { id: 0 }).await.unwrap();
        let outer = event::fake();
        outer.assert_nothing_dispatched();
        event::dispatch(OrderPlaced { id: 1 }).await.unwrap();
        {
            let inner = event::fake().only::<OtherEvent>();
            event::dispatch(OrderPlaced { id: 2 }).await.unwrap();
            event::dispatch(OtherEvent).await.unwrap();
            inner
                .assert_not_dispatched::<OrderPlaced>()
                .assert_dispatched::<OtherEvent>();
            outer
                .assert_dispatched_times::<OrderPlaced>(1)
                .assert_not_dispatched::<OtherEvent>();
        }
        event::dispatch(OrderPlaced { id: 3 }).await.unwrap();
        outer.assert_dispatched_times::<OrderPlaced>(2);
        assert_eq!(outer.dispatched::<OrderPlaced>()[1].id, 3);
        assert_eq!(*app.resolve::<Receipts>().await.0.lock().unwrap(), [0, 2]);
    })
    .await;
}

#[tokio::test]
async fn dropping_guards_out_of_order_never_restores_a_finished_fake() {
    let app = application();
    app.scope(async || {
        let outer = event::fake();
        let inner = event::fake();
        drop(outer);
        event::dispatch(OrderPlaced { id: 1 }).await.unwrap();
        inner.assert_dispatched_times::<OrderPlaced>(1);
        drop(inner);
        event::dispatch(OrderPlaced { id: 2 }).await.unwrap();
        assert_eq!(*app.resolve::<Receipts>().await.0.lock().unwrap(), [2]);
    })
    .await;
}

#[tokio::test]
async fn accepted_background_events_are_recorded_immediately_and_unpolled_futures_are_not() {
    let app = application();
    app.scope(async || {
        let events = event::fake();
        drop(event::dispatch(OrderPlaced { id: 0 }));
        events.assert_nothing_dispatched();
        event::dispatch_background(OrderPlaced { id: 1 }).unwrap();
        events.assert_dispatched_times::<OrderPlaced>(1);
        app.post("/background-orders").await.assert_ok();
        events.assert_dispatched_times::<OrderPlaced>(2);
        drop(events);
        tokio::task::yield_now().await;
        assert!(app.resolve::<Receipts>().await.0.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn background_work_keeps_the_policy_it_was_admitted_with() {
    let app = application();
    app.scope(async || {
        event::dispatch_background(OrderPlaced { id: 1 }).unwrap();
        let events = event::fake();
        let receipts = app.resolve::<Receipts>().await;
        tokio::time::timeout(Duration::from_secs(5), receipts.1.notified())
            .await
            .unwrap();
        assert_eq!(*app.resolve::<Receipts>().await.0.lock().unwrap(), [1]);
        events.assert_nothing_dispatched();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_applications_have_independent_fakes_and_recordings() {
    let first = application();
    let second = application();
    let barrier = Barrier::new(2);
    let one = first.scope(async || {
        let events = event::fake();
        barrier.wait().await;
        first.post("/orders").await.assert_ok();
        barrier.wait().await;
        events.assert_dispatched_times::<OrderPlaced>(1);
        assert!(first.resolve::<Receipts>().await.0.lock().unwrap().is_empty());
    });
    let two = second.scope(async || {
        let events = event::fake().only::<OtherEvent>();
        barrier.wait().await;
        second.post("/orders").await.assert_ok();
        barrier.wait().await;
        events.assert_nothing_dispatched();
        assert_eq!(*second.resolve::<Receipts>().await.0.lock().unwrap(), [42]);
    });
    tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(one, two) })
        .await
        .unwrap();
}

#[tokio::test]
async fn unwinding_and_cancelling_a_scope_restore_dispatch() {
    let app = application();
    app.scope(async || {
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _events = event::fake();
            panic!("test failed");
        }));
        assert!(panic.is_err());
        event::dispatch(OrderPlaced { id: 1 }).await.unwrap();
    })
    .await;

    let entered = Arc::new(Notify::new());
    let task = tokio::spawn({
        let app = app.clone();
        let entered = Arc::clone(&entered);
        async move {
            app.scope(async || {
                let _events = event::fake();
                entered.notify_one();
                std::future::pending::<()>().await;
            })
            .await;
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    app.post("/orders").await.assert_ok();
    assert_eq!(*app.resolve::<Receipts>().await.0.lock().unwrap(), [1, 42]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_requests_share_their_applications_recording() {
    let app = application();
    app.scope(async || {
        let events = event::fake();
        let mut requests = tokio::task::JoinSet::new();
        for _ in 0..32 {
            let app = app.clone();
            requests.spawn(async move {
                app.post("/orders").await.assert_ok();
            });
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(result) = requests.join_next().await {
                result.unwrap();
            }
        })
        .await
        .unwrap();
        events.assert_dispatched_times::<OrderPlaced>(32);
        assert!(app.resolve::<Receipts>().await.0.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn snapshots_share_non_clone_payloads_and_survive_the_guard() {
    struct Payload(Arc<AtomicUsize>);
    impl Drop for Payload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let app = application();
    let drops = Arc::new(AtomicUsize::new(0));
    let snapshot = app
        .scope(async || {
            let events = event::fake();
            event::dispatch(Payload(Arc::clone(&drops))).await.unwrap();
            let first = events.dispatched::<Payload>();
            let second = events.dispatched::<Payload>();
            assert!(std::ptr::eq(&*first[0], &*second[0]));
            first
        })
        .await;
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(snapshot);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn fakes_suppress_listener_errors_panics_and_dependency_resolution() {
    struct MissingService;
    async fn fail(_: Event<OrderPlaced>, _: Inject<MissingService>) {
        panic!("listener must not run");
    }
    async fn panic_listener(_: Event<OrderCancelled>) {
        panic!("listener must not run");
    }
    let app = Application::configure()
        .replace_env(Env::default())
        .with_events(|events, _| {
            events
                .listen(fail)
                .listen(panic_listener)
                .listen(|_: Event<OtherEvent>| async { Err::<(), _>(std::io::Error::other("listener failed").into()) });
        })
        .create();
    app.scope(async || {
        let events = event::fake();
        event::dispatch(OrderPlaced { id: 1 }).await.unwrap();
        event::dispatch_background(OrderPlaced { id: 2 }).unwrap();
        event::dispatch(OrderCancelled).await.unwrap();
        event::dispatch(OtherEvent).await.unwrap();
        events.assert_dispatched_times::<OrderPlaced>(2);
        events
            .assert_dispatched::<OrderCancelled>()
            .assert_dispatched::<OtherEvent>();
        drop(events);
        assert!(event::dispatch(OrderPlaced { id: 3 }).await.is_err());
    })
    .await;
}

#[test]
fn predicates_and_payload_cleanup_can_reenter_without_holding_framework_locks() {
    let (finished, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let app = application();
        laravel::testing::__run(app.scope(async || {
            let events = event::fake();
            event::dispatch(OrderPlaced { id: 42 }).await.unwrap();
            events.assert_dispatched_where::<OrderPlaced>(|event| {
                events.assert_dispatched_times::<OrderPlaced>(1);
                let _nested = event::fake();
                event.id == 42
            });
            struct ReenterOnDrop;
            impl Drop for ReenterOnDrop {
                fn drop(&mut self) {
                    let _events = event::fake();
                }
            }
            event::dispatch(ReenterOnDrop).await.unwrap();
            drop(events);
        }));
        finished.send(()).unwrap();
    });
    receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("event fakes must allow reentrancy");
}

#[tokio::test]
async fn assertion_failures_name_the_event_and_observed_count() {
    fn message(panic: Box<dyn std::any::Any + Send>) -> String {
        *panic.downcast::<String>().unwrap()
    }
    let app = application();
    app.scope(async || {
        let events = event::fake();
        let error = catch_unwind(AssertUnwindSafe(|| events.assert_dispatched::<OrderPlaced>())).unwrap_err();
        assert!(message(error).contains("OrderPlaced"));
        event::dispatch(OrderPlaced { id: 42 }).await.unwrap();
        let error = catch_unwind(AssertUnwindSafe(|| events.assert_dispatched_times::<OrderPlaced>(2))).unwrap_err();
        let text = message(error);
        assert!(text.contains("OrderPlaced") && text.contains("2 time(s)") && text.contains("recorded 1"));
        let error = catch_unwind(AssertUnwindSafe(|| {
            events.assert_dispatched_where::<OrderPlaced>(|event| event.id == 0)
        }))
        .unwrap_err();
        assert!(message(error).contains("recorded 1 event(s)"));
        let error = catch_unwind(AssertUnwindSafe(|| events.assert_not_dispatched::<OrderPlaced>())).unwrap_err();
        assert!(message(error).contains("recorded 1"));
        events.assert_not_dispatched_where::<OrderPlaced>(|event| event.id == 7);
        let error = catch_unwind(AssertUnwindSafe(|| {
            events.assert_not_dispatched_where::<OrderPlaced>(|event| event.id == 42)
        }))
        .unwrap_err();
        assert_eq!(
            message(error),
            "unexpected event `queue::event_fakes::OrderPlaced` matching the predicate: \
             1 of 1 recorded event(s) of this type match"
        );
        let error = catch_unwind(AssertUnwindSafe(|| events.assert_nothing_dispatched())).unwrap_err();
        assert!(message(error).contains("OrderPlaced"));
    })
    .await;
}

#[test]
#[should_panic(expected = "`laravel::event::fake()` can only be used inside the application")]
fn fake_requires_application_context() {
    let _events = event::fake();
}
