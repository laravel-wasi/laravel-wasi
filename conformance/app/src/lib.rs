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

pub fn configure() -> ApplicationBuilder {
    Application::configure()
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
