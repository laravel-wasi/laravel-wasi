use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::http::{Json, Query, Redirect, Request, Response, StatusCode};
use laravel::prelude::*;
use laravel::routing::{Params, Router};
use serde::Serialize;

#[laravel::query]
#[derive(Serialize)]
struct QueryInput {
    a: String,
    b: i64,
}

#[laravel::input]
#[validate(anyone)]
struct EchoInput {
    #[validate(required)]
    message: String,
}

#[laravel::input]
#[validate(anyone)]
struct ValidateInput {
    #[validate(required, min_length(2))]
    name: String,
    #[validate(required, email)]
    email: String,
}

#[laravel::query]
struct SessionValue {
    value: String,
}

#[derive(Clone, Default)]
struct QueueConformanceLog(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl QueueConformanceLog {
    fn push(&self, entry: impl Into<String>) {
        self.0.lock().expect("queue log lock").push(entry.into());
    }

    fn all(&self) -> Vec<String> {
        self.0.lock().expect("queue log lock").clone()
    }
}

#[derive(laravel::queue::Queueable)]
struct ConformanceRecordJob {
    label: String,
}

#[laravel::queue::job(name = "conformance.record")]
impl ConformanceRecordJob {
    async fn handle(self, log: laravel::container::Inject<QueueConformanceLog>) {
        log.push(self.label);
    }
}

#[derive(laravel::queue::Queueable)]
struct ConformanceFlakyJob {
    label: String,
    fail_until: u32,
}

#[laravel::queue::job(name = "conformance.flaky", tries = 2)]
impl ConformanceFlakyJob {
    async fn handle(
        self,
        log: laravel::container::Inject<QueueConformanceLog>,
        attempt: &laravel::queue::Attempt,
    ) -> laravel::Result<()> {
        let num = attempt.number();
        if num <= self.fail_until {
            return Err(laravel::abort_with(500, format!("attempt {num} failed")));
        }
        log.push(format!("{}:ok@{num}", self.label));
        Ok(())
    }
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_config(|config, _| {
            use laravel::config::features::Store as FeatureStore;
            use laravel::config::mail::{MailerConfig, Resend};
            use laravel::config::workflow::StoreConfig as WorkflowStore;
            config.mail.from = laravel::mail::Address::new("no-reply@conformance.test");
            config.mail.add_mailer("log", MailerConfig::Log);
            config
                .mail
                .add_mailer("resend", Resend::new("re_conformance_key"));
            config.queue.default = "sync".into();
            config.workflow.default = "memory".into();
            config
                .workflow
                .stores
                .insert("memory".into(), WorkflowStore::Memory);
            config.features.store = FeatureStore::Memory;
        })
        .with_views(|views, _| {
            views.embed(laravel::embed!("resources/views"));
        })
        .with_routing(|routing, _| {
            routing.web(web_routes).api(api_routes).health("/up");
        })
}

fn web_routes(route: &mut Router) {
    route.get("/", || async { "laravel-wasi conformance" });

    route.get("/json", || async {
        Json(serde_json::json!({
            "status": "ok",
            "framework": laravel::VERSION,
        }))
    });

    route.get(
        "/params/{name}",
        |Params(name): Params<String>| async move {
            Json(serde_json::json!({
                "greeting": format!("hello, {name}"),
            }))
        },
    );

    route.get(
        "/query",
        |Query(q): Query<QueryInput>| async move { Json(q) },
    );

    route.get("/headers", |request: Request| async move {
        let value = request
            .header("x-conformance-id")
            .unwrap_or("missing")
            .to_string();
        Response::new(Json(serde_json::json!({ "echo": value })))
            .with_header("x-conformance-echo", &value)
    });

    route.get("/status/418", || async {
        Response::new("short and stout").with_status(StatusCode::IM_A_TEAPOT)
    });

    route.get(
        "/session/set",
        |Query(q): Query<SessionValue>, session: Session| async move {
            session.put("conformance", &q.value);
            Json(serde_json::json!({ "stored": q.value }))
        },
    );

    route.get("/session/get", |session: Session| async move {
        let value: Option<String> = session.get("conformance");
        Json(serde_json::json!({ "value": value }))
    });

    route.get("/view", || async {
        view("conformance", data! { "title" => "Laravel WASI" })
    });

    route.get("/cache/roundtrip", || async {
        let _ = laravel::cache::put("conformance:key", "cached", 60.seconds()).await;
        let got: Option<String> = laravel::cache::get("conformance:key").await.ok().flatten();
        Json(serde_json::json!({
            "hit": got.as_deref() == Some("cached"),
            "value": got,
        }))
    });

    route.get("/db/wasi", || async {
        use laravel::config::database::{ConnectionConfig, Database};
        use laravel::db::sqlx_wasi::{MemorySqlTransport, SqlTransport};
        use laravel::db::{self, DatabaseManager, Driver, col, is_unique_violation, values};
        use std::sync::Arc;

        let run = async || -> laravel::Result<serde_json::Value> {
            let transport: Arc<dyn SqlTransport> = Arc::new(MemorySqlTransport::new());
            let conn = DatabaseManager::new(&Database::default(), "/tmp").connect(
                ConnectionConfig::wasi_transport("conformance-mem", transport),
            )?;
            assert_eq!(conn.driver(), Driver::Sqlite);

            conn.schema()
                .create("items", |table| {
                    table.id();
                    table.string("name").unique();
                    table.integer("qty").default(0);
                })
                .await?;

            let first_id = conn
                .table("items")
                .insert_get_id(values! { "name": "alpha", "qty": 10_i64 }, "id")
                .await?;
            let dup_err = conn
                .table("items")
                .insert(values! { "name": "alpha", "qty": 20_i64 })
                .await
                .expect_err("duplicate must fail");
            let unique_detected = is_unique_violation(&dup_err);

            conn.transaction(async |tx| {
                db::query!(tx, "INSERT INTO items (name, qty) VALUES ('beta', 30)")
                    .insert()
                    .await?;
                Ok(())
            })
            .await?;

            let rows: Vec<(String, i64)> = conn
                .table("items")
                .select(["name", "qty"])
                .filter(col("qty").ge(10_i64))
                .order_by("id")
                .get()
                .await?;

            Ok(serde_json::json!({
                "ok": true,
                "first_id": first_id,
                "unique_detected": unique_detected,
                "count": rows.len(),
                "names": rows.into_iter().map(|(name, _)| name).collect::<Vec<_>>(),
            }))
        };

        match run().await {
            Ok(body) => Response::new(Json(body)),
            Err(err) => Response::new(Json(serde_json::json!({
                "ok": false,
                "error": err.to_string(),
            })))
            .with_status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    });

    route.get("/rate-limit/wasi", || async {
        use laravel::cache::{self, KvBackend, KvStore, Store};
        use laravel::config::Env;
        use laravel::config::cache::{DatabaseStore as DatabaseStoreConfig, StoreConfig};
        use laravel::config::database::ConnectionConfig;
        use laravel::db;
        use laravel::db::sqlx_wasi::{MemorySqlTransport, SqlTransport};
        use laravel::rate_limit::{self, Limit};
        use std::collections::BTreeMap;
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        #[derive(Default)]
        struct LocalKv(Mutex<BTreeMap<String, Vec<u8>>>);

        impl KvBackend for LocalKv {
            fn get<'a>(
                &'a self,
                key: &'a str,
            ) -> Pin<Box<dyn Future<Output = laravel::Result<Option<Vec<u8>>>> + Send + 'a>>
            {
                let value = self.0.lock().expect("kv lock").get(key).cloned();
                Box::pin(async move { Ok(value) })
            }

            fn put<'a>(
                &'a self,
                key: &'a str,
                value: Vec<u8>,
                _ttl: Option<Duration>,
            ) -> Pin<Box<dyn Future<Output = laravel::Result<()>> + Send + 'a>> {
                self.0
                    .lock()
                    .expect("kv lock")
                    .insert(key.to_owned(), value);
                Box::pin(async { Ok(()) })
            }

            fn delete<'a>(
                &'a self,
                key: &'a str,
            ) -> Pin<Box<dyn Future<Output = laravel::Result<()>> + Send + 'a>> {
                self.0.lock().expect("kv lock").remove(key);
                Box::pin(async { Ok(()) })
            }

            fn list<'a>(
                &'a self,
                prefix: &'a str,
            ) -> Pin<Box<dyn Future<Output = laravel::Result<Vec<String>>> + Send + 'a>>
            {
                let keys = self
                    .0
                    .lock()
                    .expect("kv lock")
                    .keys()
                    .filter(|k| k.starts_with(prefix))
                    .cloned()
                    .collect();
                Box::pin(async move { Ok(keys) })
            }
        }

        let run = async || -> laravel::Result<serde_json::Value> {
            let transport: Arc<dyn SqlTransport> = Arc::new(MemorySqlTransport::new());
            let app = Application::configure()
                .replace_env(Env::default())
                .with_config(move |config, _| {
                    config.database.default = "wasi".into();
                    config.database.connections.insert(
                        "wasi".into(),
                        ConnectionConfig::wasi_transport("conformance-rl", Arc::clone(&transport)),
                    );
                    config.cache.default = "database".into();
                    config.cache.add_store(
                        "database",
                        StoreConfig::Database(DatabaseStoreConfig::default()),
                    );
                })
                .create();

            let (
                counter,
                lock_acquired,
                lock_contended,
                first_rem,
                second_rem,
                throttled,
                reset_rem,
            ) = app
                .scope(async || -> laravel::Result<_> {
                    let conn = db::default_connection()?;
                    conn.schema()
                        .create("cache", |table| {
                            table.string("key").primary();
                            table.text("value");
                            table.timestamp("expiration").index();
                        })
                        .await?;
                    conn.schema()
                        .create("cache_locks", |table| {
                            table.string("key").primary();
                            table.string("owner");
                            table.timestamp("expiration").index();
                        })
                        .await?;

                    let c1 = cache::increment_or_add("hits", 2, Duration::from_secs(60)).await?;
                    let c2 = cache::increment_or_add("hits", 3, Duration::from_secs(60)).await?;
                    let _ = c1;

                    let lock = cache::lock("conformance:job", Duration::from_secs(30))?;
                    let lock_acquired = lock.acquire().await?;
                    let contender = cache::lock("conformance:job", Duration::from_secs(30))?;
                    let lock_contended = !contender.acquire().await?;
                    let _ = lock.release().await?;

                    let limit = Limit::per_minute(2);
                    let first = rate_limit::attempt("conformance:rl", limit)
                        .await?
                        .expect("first attempt allowed");
                    let second = rate_limit::attempt("conformance:rl", limit)
                        .await?
                        .expect("second attempt allowed");
                    let third = rate_limit::attempt("conformance:rl", limit).await?;
                    let throttled = third
                        .err()
                        .is_some_and(|denied| denied.retry_after().as_secs() > 0);
                    rate_limit::clear("conformance:rl").await?;
                    let reset = rate_limit::attempt("conformance:rl", limit)
                        .await?
                        .expect("allowed after clear");

                    Ok((
                        c2,
                        lock_acquired,
                        lock_contended,
                        first.remaining(),
                        second.remaining(),
                        throttled,
                        reset.remaining(),
                    ))
                })
                .await?;

            // Also verify KvStore plain value round-trip and non-atomic rejection.
            let kv_store = KvStore::new(Arc::new(LocalKv::default()));
            kv_store
                .put("k", "\"v\"".into(), Duration::from_secs(60))
                .await?;
            let kv_hit = kv_store.get("k").await?.as_deref() == Some("\"v\"");
            let kv_rejects_atomic = kv_store.increment("k", 1).await.is_err();

            Ok(serde_json::json!({
                "ok": true,
                "counter": counter,
                "lock_acquired": lock_acquired,
                "lock_contended": lock_contended,
                "first_remaining": first_rem,
                "second_remaining": second_rem,
                "throttled": throttled,
                "reset_remaining": reset_rem,
                "kv_hit": kv_hit,
                "kv_rejects_atomic": kv_rejects_atomic,
            }))
        };

        match run().await {
            Ok(body) => Response::new(Json(body)),
            Err(err) => Response::new(Json(serde_json::json!({
                "ok": false,
                "error": err.to_string(),
            })))
            .with_status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    });

    route.get("/queue/wasi", || async {
        use laravel::config::Env;
        use laravel::config::database::ConnectionConfig as DbConfig;
        use laravel::config::queue::{
            ConnectionConfig as QueueConfig, DatabaseFailedJobs, DatabaseQueue, FailedJobs,
        };
        use laravel::queue::events::JobOutcome;
        use laravel::queue::{DeliveryAction, TickOptions};
        use std::sync::Arc;

        let run = async || -> laravel::Result<serde_json::Value> {
            let transport: Arc<dyn laravel::db::sqlx_wasi::SqlTransport> =
                Arc::new(laravel::db::sqlx_wasi::MemorySqlTransport::new());
            let log = QueueConformanceLog::default();
            let log_for_app = log.clone();

            let app = Application::configure()
                .replace_env(Env::default())
                .with_config(move |config, _| {
                    config.database.default = "wasi".into();
                    config.database.connections.insert(
                        "wasi".into(),
                        DbConfig::wasi_transport("conformance-queue", Arc::clone(&transport)),
                    );
                    config.queue.default = "database".into();
                    config.queue.connections.insert(
                        "database".into(),
                        QueueConfig::Database(DatabaseQueue {
                            connection: Some("wasi".into()),
                            table: "jobs".into(),
                            queue: "default".into(),
                        }),
                    );
                    config.queue.failed = FailedJobs::Database(DatabaseFailedJobs {
                        connection: Some("wasi".into()),
                        table: "failed_jobs".into(),
                    });
                })
                .with_services(move |services| {
                    services.instance(log_for_app);
                })
                .create();

            let (tick1_processed, tick1_remaining, tick2_processed, failed_count, push_acked) = app
                .scope(async || -> laravel::Result<(u64, bool, u64, i64, bool)> {
                    let conn = laravel::db::default_connection()?;
                    conn.query(
                        "CREATE TABLE IF NOT EXISTS jobs (
                            id INTEGER PRIMARY KEY AUTOINCREMENT,
                            queue VARCHAR(255) NOT NULL,
                            payload TEXT NOT NULL,
                            attempts INTEGER NOT NULL DEFAULT 0,
                            reserved_at TIMESTAMP(6),
                            available_at TIMESTAMP(6) NOT NULL,
                            created_at TIMESTAMP(6) NOT NULL
                        )",
                    )
                    .statement()
                    .await?;
                    conn.query(
                        "CREATE TABLE IF NOT EXISTS failed_jobs (
                            id INTEGER PRIMARY KEY AUTOINCREMENT,
                            job_id VARCHAR(36) NOT NULL UNIQUE,
                            connection VARCHAR(255) NOT NULL,
                            queue VARCHAR(255) NOT NULL,
                            payload TEXT NOT NULL,
                            error TEXT NOT NULL,
                            failed_at TIMESTAMP(6) NOT NULL
                        )",
                    )
                    .statement()
                    .await?;

                    ConformanceRecordJob {
                        label: "one".into(),
                    }
                    .dispatch()
                    .await?;
                    ConformanceFlakyJob {
                        label: "retry".into(),
                        fail_until: 1,
                    }
                    .dispatch()
                    .await?;
                    ConformanceFlakyJob {
                        label: "fail".into(),
                        fail_until: 5,
                    }
                    .dispatch()
                    .await?;

                    let t1 = laravel::queue::work_tick(TickOptions {
                        max_jobs: 1,
                        max_time_ms: 10_000,
                        ..Default::default()
                    })
                    .await?;
                    let t2 = laravel::queue::work_tick(TickOptions {
                        max_jobs: 10,
                        max_time_ms: 10_000,
                        ..Default::default()
                    })
                    .await?;

                    let failed: i64 = conn
                        .query("SELECT COUNT(*) FROM failed_jobs")
                        .scalar()
                        .await?
                        .unwrap_or(0);

                    ConformanceRecordJob {
                        label: "pushed".into(),
                    }
                    .dispatch()
                    .await?;
                    let payload: String = conn
                        .table("jobs")
                        .order_by("id")
                        .value("payload")
                        .await?
                        .ok_or_else(|| laravel::abort_with(500, "missing payload"))?;
                    let delivered =
                        laravel::queue::process_delivery("workers", "default", payload, 1).await?;
                    let push_ok = delivered.outcome == JobOutcome::Succeeded
                        && delivered.action == DeliveryAction::Ack;

                    Ok((
                        t1.processed,
                        t1.remaining_hint,
                        t2.processed,
                        failed,
                        push_ok,
                    ))
                })
                .await?;

            Ok(serde_json::json!({
                "ok": true,
                "tick1_processed": tick1_processed,
                "tick1_remaining": tick1_remaining,
                "tick2_processed": tick2_processed,
                "failed_count": failed_count,
                "push_acked": push_acked,
                "recorded": log.all(),
            }))
        };

        match run().await {
            Ok(body) => Response::new(Json(body)),
            Err(err) => Response::new(Json(serde_json::json!({
                "ok": false,
                "error": err.to_string(),
            })))
            .with_status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    });

    route.get("/schedule/wasi", || async move {
        use laravel::config::Env;
        use laravel::config::cache::{DatabaseStore, StoreConfig};
        use laravel::config::database::ConnectionConfig as DbConfig;
        use laravel::container::Inject;
        use laravel::schedule::{ScheduleTickOptions, run_tick};

        #[derive(Clone, Default)]
        struct ConformanceScheduleLog(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

        impl ConformanceScheduleLog {
            fn push(&self, entry: impl Into<String>) {
                self.0.lock().unwrap().push(entry.into());
            }
            fn all(&self) -> Vec<String> {
                let mut v = self.0.lock().unwrap().clone();
                v.sort();
                v
            }
        }

        let run = async || -> laravel::Result<serde_json::Value> {
            let transport: std::sync::Arc<dyn laravel::db::sqlx_wasi::SqlTransport> =
                std::sync::Arc::new(laravel::db::sqlx_wasi::MemorySqlTransport::new());
            let log = ConformanceScheduleLog::default();
            let log_for_app = log.clone();

            let app = Application::configure()
                .replace_env(Env::default())
                .with_config(move |config, _| {
                    config.app.env = laravel::config::app::Environment::Local;
                    config.app.key =
                        Some("base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into());
                    config.database.default = "wasi".into();
                    config.database.connections.insert(
                        "wasi".into(),
                        DbConfig::wasi_transport(
                            "conformance-schedule",
                            std::sync::Arc::clone(&transport),
                        ),
                    );
                    config.cache.default = "database".into();
                    config.cache.stores.insert(
                        "database".into(),
                        StoreConfig::Database(DatabaseStore {
                            connection: Some("wasi".into()),
                            table: "cache".into(),
                            lock_connection: Some("wasi".into()),
                            lock_table: "cache_locks".into(),
                            prune_every: None,
                        }),
                    );
                })
                .with_services(move |services| {
                    services.instance(log_for_app);
                })
                .with_schedule(|schedule, _| {
                    schedule.use_cache("database");
                    schedule
                        .call(|log: Inject<ConformanceScheduleLog>| async move {
                            log.push("every_minute");
                        })
                        .name("conformance_every_minute")
                        .every_minute()
                        .without_overlapping();
                    schedule
                        .call(|log: Inject<ConformanceScheduleLog>| async move {
                            log.push("hourly_once");
                        })
                        .name("conformance_hourly_once")
                        .hourly()
                        .on_one_runner();
                })
                .create();

            let (r1, r2, r3) = app
                .scope(async || -> laravel::Result<_> {
                    let conn = laravel::db::connection("wasi")?;
                    conn.schema()
                        .create("cache", |table| {
                            table.string("key").primary();
                            table.text("value");
                            table.timestamp("expiration").index();
                        })
                        .await?;
                    conn.schema()
                        .create("cache_locks", |table| {
                            table.string("key").primary();
                            table.string("owner");
                            table.timestamp("expiration").index();
                        })
                        .await?;

                    // 2026-01-01T00:15:00Z -> only every_minute is due
                    let r1 = run_tick(ScheduleTickOptions {
                        now_unix_ms: Some(1_767_226_500_000),
                    })
                    .await?;
                    // 2026-01-01T01:00:00Z -> both due
                    let r2 = run_tick(ScheduleTickOptions {
                        now_unix_ms: Some(1_767_229_200_000),
                    })
                    .await?;
                    // Same :00 minute -> hourly_once skipped by on_one_runner lock
                    let r3 = run_tick(ScheduleTickOptions {
                        now_unix_ms: Some(1_767_229_200_000),
                    })
                    .await?;
                    Ok((r1, r2, r3))
                })
                .await?;

            Ok(serde_json::json!({
                "ok": true,
                "tick1_due": r1.due,
                "tick1_ran": r1.ran,
                "tick2_due": r2.due,
                "tick2_ran": r2.ran,
                "tick3_ran": r3.ran,
                "tick3_skipped_locked": r3.skipped_locked,
                "recorded": log.all(),
            }))
        };

        match run().await {
            Ok(body) => Response::new(Json(body)),
            Err(err) => Response::new(Json(serde_json::json!({
                "ok": false,
                "error": err.to_string(),
            })))
            .with_status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    });

    route.get("/http/client", || async {
        use std::time::Duration;

        use laravel::http::client::{self, Attachment};
        use laravel::stream::StreamExt as _;

        let run = async || -> laravel::Result<serde_json::Value> {
            let fake = client::fake()
                .with(
                    "https://api.example.test/retry",
                    client::sequence()
                        .push(client::response().status(503))
                        .push(client::response().json(serde_json::json!({ "ok": true }))),
                )
                .with(
                    "https://api.example.test/upload",
                    |req: &client::Request| {
                        let has_note = req.files().iter().any(|f| {
                            f.name() == "file"
                                && f.file_name() == "hello.txt"
                                && f.contents() == b"payload"
                        });
                        client::response().json(serde_json::json!({ "uploaded": has_note }))
                    },
                )
                .with(
                    "https://api.example.test/stream",
                    client::response().body("chunk-a-chunk-b"),
                );

            let retry_resp = client::get("https://api.example.test/retry")
                .retry(2, Duration::from_millis(1))
                .await?;
            let retry_body: serde_json::Value = retry_resp.json()?;

            let upload_resp = client::post("https://api.example.test/upload")
                .form([("k", "v")])
                .attach(
                    "file",
                    Attachment::from_data(b"payload".as_slice(), "hello.txt"),
                )
                .await?;
            let upload_body: serde_json::Value = upload_resp.json()?;

            let stream_resp = client::get("https://api.example.test/stream")
                .stream()
                .await?;
            let mut chunks = stream_resp.chunks();
            let mut streamed = String::new();
            while let Some(chunk) = chunks.next().await {
                streamed.push_str(&String::from_utf8_lossy(&chunk?));
            }

            Ok(serde_json::json!({
                "ok": true,
                "retry_ok": retry_body["ok"],
                "uploaded": upload_body["uploaded"],
                "streamed": streamed,
                "sent_count": fake.recorded().len(),
            }))
        };

        match run().await {
            Ok(body) => Response::new(Json(body)),
            Err(err) => Response::new(Json(serde_json::json!({
                "ok": false,
                "error": err.to_string(),
            })))
            .with_status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    });

    route.get("/mail/wasi", || async {
        use laravel::http::client;
        use laravel::mail::{self, Address, Attachment, Mailable, Message};
        use laravel::notification::{self, ReceivesMail};

        struct ConformanceUser;
        impl ReceivesMail for ConformanceUser {
            fn mail_address(&self) -> Option<Address> {
                Some(Address::new("user@conformance.test"))
            }
        }

        struct ConformanceAlert;
        #[laravel::notification]
        impl ConformanceAlert {
            fn mail(&self, _: &ConformanceUser) -> laravel::Result<impl Mailable> {
                Ok(Message::new().subject("Conformance Alert").text("Hello"))
            }
        }

        let run = async || -> laravel::Result<serde_json::Value> {
            let log_sent = mail::mailer("log")
                .to("log@conformance.test")
                .send(Message::new().subject("Log").text("Body"))
                .await?;

            let http_fake =
                client::fake().with("https://api.resend.com/emails", |req: &client::Request| {
                    let bearer_ok =
                        req.header("authorization") == Some("Bearer re_conformance_key");
                    let idem_ok = req.header("idempotency-key").is_some();
                    if bearer_ok && idem_ok {
                        client::response().json(serde_json::json!({ "id": "re_conf_1" }))
                    } else {
                        client::response()
                            .status(401)
                            .json(serde_json::json!({ "message": "bad auth" }))
                    }
                });
            let resend_sent = mail::mailer("resend")
                .to("api@conformance.test")
                .send(
                    Message::new()
                        .subject("Resend Conformance")
                        .text("Body")
                        .attach(Attachment::from_bytes(b"hi".to_vec(), "a.txt")),
                )
                .await?;
            let resend_requests = http_fake.recorded().len();
            drop(http_fake);

            let mail_fake = mail::fake();
            mail::to("fake@conformance.test")
                .send(
                    Message::new()
                        .subject("Fake Conformance")
                        .text("Recorded")
                        .attach(Attachment::from_bytes(b"ok".to_vec(), "b.txt")),
                )
                .await?;
            mail_fake.assert_sent_times::<Message>(1);
            drop(mail_fake);

            let notif_fake = notification::fake();
            notification::to(&ConformanceUser)
                .send(ConformanceAlert)
                .await?;
            notif_fake.assert_sent_times::<ConformanceAlert>(1);

            Ok(serde_json::json!({
                "ok": true,
                "log_empty_id": log_sent.id().is_none(),
                "resend_id": resend_sent.id(),
                "resend_requests": resend_requests,
                "mail_fake_ok": true,
                "notification_fake_ok": true,
            }))
        };

        match run().await {
            Ok(body) => Response::new(Json(body)),
            Err(err) => Response::new(Json(serde_json::json!({
                "ok": false,
                "error": err.to_string(),
            })))
            .with_status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    });

    // D7: events, workflows (memory store), and feature flags (memory store).
    route.get("/d7/wasi", || async {
        use laravel::event::{self, Event};
        use laravel::feature::{HasFeatures, ScopeKey, flag};
        use laravel::queue::Queueable;
        use laravel::workflow::{self, Run, Status, workflow};

        #[derive(Event, Clone)]
        struct ConformancePing;

        #[derive(Queueable)]
        struct ConformanceFlow {
            seed: u32,
        }

        #[workflow(name = "conformance.d7.flow", queue = "default")]
        impl ConformanceFlow {
            async fn handle(self, run: &Run) -> laravel::Result<u32> {
                let step_val = run
                    .step("compute", async { Ok::<_, laravel::Error>(self.seed + 10) })
                    .await?;
                Ok(step_val)
            }
        }

        struct ConformanceMember(u64);
        impl HasFeatures for ConformanceMember {
            fn feature_key(&self) -> ScopeKey {
                ScopeKey::new("conformance_member", self.0)
            }
        }

        #[flag]
        async fn conformance_flag(member: &ConformanceMember) -> bool {
            member.0.is_multiple_of(2)
        }

        let run = async || -> laravel::Result<serde_json::Value> {
            let ev_fake = event::fake();
            ConformancePing.dispatch().await?;
            ev_fake.assert_dispatched::<ConformancePing>();
            drop(ev_fake);

            let run_id = ConformanceFlow { seed: 32 }.start().await?;
            let info = workflow::find(run_id).await?;
            let workflow_output = info
                .as_ref()
                .filter(|r| r.status() == Status::Completed)
                .and_then(|r| r.output::<u32>().ok().flatten());

            let even = ConformanceMember(2);
            let odd = ConformanceMember(3);
            let even_default = even.features().active(conformance_flag).await?;
            let odd_default = odd.features().active(conformance_flag).await?;
            odd.features().activate(conformance_flag).await?;
            let odd_override = odd.features().active(conformance_flag).await?;
            odd.features().forget(conformance_flag).await?;

            Ok(serde_json::json!({
                "ok": true,
                "event_fake_ok": true,
                "workflow_output": workflow_output,
                "feature_ok": even_default && !odd_default && odd_override,
            }))
        };

        match run().await {
            Ok(body) => Response::new(Json(body)),
            Err(err) => Response::new(Json(serde_json::json!({
                "ok": false,
                "error": err.to_string(),
            })))
            .with_status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    });

    // D5: storage disk operations via storage::fake (in-memory backend on Wasm, temp dir on native).
    route.get("/storage/wasi", || async {
        use laravel::storage;

        let run = async || -> laravel::Result<serde_json::Value> {
            let disk = storage::fake("public")?;
            disk.put("d5/hello.txt", "hello storage").await?;
            let exists = disk.exists("d5/hello.txt").await?;
            let got = disk.get("d5/hello.txt").await?;
            disk.copy("d5/hello.txt", "d5/copied.txt").await?;
            disk.move_to("d5/copied.txt", "d5/moved.txt").await?;
            let moved_bytes = disk.get("d5/moved.txt").await?;
            let copied_missing = disk.missing("d5/copied.txt").await?;
            disk.delete_directory("d5").await?;
            let dir_gone = !disk.directory_exists("d5").await?;

            Ok(serde_json::json!({
                "ok": true,
                "exists": exists,
                "body": String::from_utf8_lossy(&got),
                "moved": String::from_utf8_lossy(&moved_bytes),
                "copied_missing": copied_missing,
                "dir_gone": dir_gone,
            }))
        };

        match run().await {
            Ok(body) => Response::new(Json(body)),
            Err(err) => Response::new(Json(serde_json::json!({
                "ok": false,
                "error": err.to_string(),
            })))
            .with_status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    });
}

fn api_routes(route: &mut Router) {
    route.post("/echo", |Valid(input): Valid<EchoInput>| async move {
        (
            StatusCode::CREATED,
            Json(serde_json::json!({ "echo": input.message })),
        )
    });

    route.post(
        "/validate",
        |Valid(input): Valid<ValidateInput>| async move {
            Json(serde_json::json!({
                "valid": true,
                "name": input.name,
                "email": input.email,
            }))
        },
    );

    route.post("/redirect", || async { Redirect::to("/json") });
}
