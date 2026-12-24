//! The application `scripts/test-wasi-app.sh` and `scripts/test-workers-app.sh` serve: a route for
//! each thing an entry has to get right. `tests/workers-app` builds this file as a Worker.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel::http::middleware::LimitBody;
use laravel::http::sse::{Event, EventStream};
use laravel::http::{Request, Streamed, UploadedFile};
use laravel::routing::Router;
use laravel::validation::{Valid, Validate};

#[cfg(target_os = "wasi")]
mod auth;
#[cfg(target_os = "wasi")]
mod triggers;

#[cfg(target_os = "wasi")]
laravel::db::migrations!(fn migrations = "database/migrations");

/// How many times the application was configured in this instance.
static BOOTS: AtomicUsize = AtomicUsize::new(0);
/// How many requests this instance has answered.
static REQUESTS: AtomicUsize = AtomicUsize::new(0);
/// Whether the task `/detached` left behind ran to its end.
static DETACHED: AtomicBool = AtomicBool::new(false);

fn configure() -> ApplicationBuilder {
    BOOTS.fetch_add(1, Ordering::SeqCst);
    let application = Application::configure();
    // A guest runs its migrations when its host asks it to, over the console bridge.
    #[cfg(target_os = "wasi")]
    let application = application
        .with_migrations(migrations())
        // This crate isn't named `app`, where seeders are looked for.
        .with_seeders(|seeders, _| {
            seeders.discover(env!("CARGO_CRATE_NAME"));
        })
        .with_schedule(|schedule, _| {
            triggers::register_schedule(schedule);
        });
    application
        // Neither a component nor a Worker is deployed with `resources` or `public`: the translations,
        // the views and Vite's manifest are compiled in, and the host serves the built files.
        .with_services(|app| {
            app.translations(laravel::embed!("resources/lang"));
        })
        .with_views(|views, _| {
            views
                .embed(laravel::embed!("resources/views"))
                .vite_manifest(include_bytes!("../public/build/manifest.json"));
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(laravel::inertia::middleware(HandleInertiaRequests));
            });
        })
        .with_config(|config, _| {
            // The default connection again, now asking for a certificate that a trusted authority signed.
            #[cfg(target_os = "wasi")]
            if let Some(connection) = config.database.connections.get(&config.database.default) {
                let mut verified = connection.clone();
                if let laravel::config::database::Source::Url(url) = &mut verified.source {
                    *url = url.replace("sslmode=require", "sslmode=verify-full");
                }
                config.database.add_connection("verified", verified);
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            {
                use laravel::config::features::Store as FeatureStore;
                use laravel::config::mail::{MailerConfig, Resend, Ses};
                use laravel::config::workflow::StoreConfig as WorkflowStore;
                config.mail.from = laravel::mail::Address::new("no-reply@workers.test");
                config.mail.add_mailer(
                    "resend",
                    Resend::new("re_workers_secret").endpoint("http://127.0.0.1:18796"),
                );
                config.mail.add_mailer(
                    "ses",
                    Ses::new()
                        .region("us-east-1")
                        .endpoint("http://127.0.0.1:18796")
                        .credentials("AKIAWORKERS", "workers-secret-key"),
                );
                config.mail.add_mailer("log", MailerConfig::Log);
                config.queue.default = "sync".into();
                config.workflow.default = "memory".into();
                config
                    .workflow
                    .stores
                    .insert("memory".into(), WorkflowStore::Memory);
                config.features.store = FeatureStore::Memory;
            }
            #[cfg(all(
                not(target_os = "wasi"),
                not(all(target_arch = "wasm32", target_os = "unknown"))
            ))]
            let _ = config;
        })
        .with_auth(|auth, _| {
            #[cfg(target_os = "wasi")]
            auth.session::<laravel::model::Users<auth::User>>();
            #[cfg(not(target_os = "wasi"))]
            let _ = auth;
        })
        .with_routing(routes)
}

struct HandleInertiaRequests;

impl laravel::inertia::Middleware for HandleInertiaRequests {
    async fn share(&self, _: &Request) -> laravel::Result<laravel::inertia::Props> {
        Ok(laravel::inertia::props! { name => laravel::config().app.name.clone() })
    }
}

fn routes(routing: &mut laravel::routing::Routing, _: &laravel::config::Config) {
    routing.web(|route: &mut Router| {
        route.get("/", || async {
            laravel::inertia::render(
                "Welcome",
                laravel::inertia::props! { laravelVersion => laravel::VERSION },
            )
        });
        // The session: a count kept across requests, and a write that needs the CSRF token.
        route.get("/visits", |session: laravel::session::Session| async move {
            let visits = session.get::<u32>("visits").unwrap_or_default() + 1;
            session.put("visits", visits);
            format!("visits={visits}")
        });
        route.post("/visits", |session: laravel::session::Session| async move {
            session.forget("visits");
            "forgotten"
        });
        #[cfg(target_os = "wasi")]
        auth::routes(route);
    });
    {
        routing.api(|route: &mut Router| {
            route.get("/", || async { "Hello from Laravel" });
            route.get("/instance", || async {
                let requests = REQUESTS.fetch_add(1, Ordering::SeqCst) + 1;
                format!("boots={} requests={requests}", BOOTS.load(Ordering::SeqCst))
            });
            route.post("/echo", |body: String| async move { body });
            // Files on the host's `uploads` disk, which only the laravel-wasi host serves.
            #[cfg(feature = "host-blob")]
            storage_routes(route);
            // A password hashed and checked at the configured cost, and a value encrypted and read back.
            route.get("/hash", || async {
                let hash = laravel::hash::make("secret-password").await?;
                let right = laravel::hash::check("secret-password", &hash).await;
                let wrong = laravel::hash::check("another-password", &hash).await;
                laravel::Result::<String>::Ok(format!("right={right} wrong={wrong}"))
            });
            route.get("/crypt", || async {
                let sealed = laravel::crypt::encrypt_string("for your eyes only")?;
                let opened = laravel::crypt::decrypt_string(&sealed)?;
                laravel::Result::<String>::Ok(format!(
                    "sealed={} opened={opened}",
                    sealed != opened
                ))
            });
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
            // Czech has a plural of its own for two to four.
            route.get("/translated", || async {
                laravel::lang::set_locale("cs");
                format!(
                    "{}: {}",
                    laravel::lang::get!("Dashboard"),
                    laravel::lang::choice!(3, ":count comment", ":count comments"),
                )
            });
            // What a host's limits are for: a handler that never stops computing, one that never
            // stops waiting, one that takes more memory than it is allowed, a stream that outlasts them, and a slow one.
            #[cfg(target_os = "wasi")]
            {
                route.get("/burn", || async {
                    let mut turns = 0_u64;
                    loop {
                        turns = std::hint::black_box(turns.wrapping_add(1));
                    }
                    #[expect(unreachable_code, reason = "names the handler's response type")]
                    ""
                });
                route.get("/wait", || async {
                    laravel::task::sleep(Duration::from_secs(600)).await;
                    "waited"
                });
                route.get("/grow", || async {
                    let block = vec![1_u8; 1 << 30];
                    format!("grew by {}", std::hint::black_box(block).len())
                });
                route.get("/drip", || async {
                    Streamed::channel(|sender| async move {
                        for chunk in 0..120 {
                            laravel::task::sleep(Duration::from_millis(250)).await;
                            sender.send(format!("chunk {chunk}\n")).await?;
                        }
                        Ok(())
                    })
                });
                route.get("/slow", || async {
                    laravel::task::sleep(Duration::from_secs(2)).await;
                    "slow"
                });
            }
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
            // Exercises the HTTP client end-to-end (GET + headers, POST JSON, multipart, streaming,
            // and redirect::Policy::none) against the local mock server started by `test-workers-app.sh`.
            route.get("/client-roundtrip", || async move {
                use laravel::http::client::reqwest::redirect::Policy;
                use laravel::http::client::{self, Attachment};
                use laravel::stream::StreamExt as _;

                let base = "http://127.0.0.1:18796";

                let get_resp = client::get(format!("{base}/echo"))
                    .header("x-d6-check", "workers")
                    .configure_transport(|t| {
                        let mut headers = laravel::http::HeaderMap::new();
                        headers.insert(
                            laravel::http::header::HeaderName::from_static("x-d6-unicode"),
                            laravel::http::header::HeaderValue::from_bytes("José".as_bytes())
                                .expect("valid header bytes"),
                        );
                        t.default_headers(headers)
                    })
                    .await?;
                let get_status = get_resp.status().as_u16();
                let echoed_header = get_resp.header("x-d6-echo").unwrap_or_default().to_owned();
                let echoed_unicode = get_resp
                    .headers()
                    .get("x-d6-unicode-echo")
                    .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
                    .unwrap_or_default()
                    .to_owned();
                let get_body = get_resp.text().into_owned();

                let post_resp = client::post(format!("{base}/json"))
                    .body(r#"{"hello":"d6"}"#, "application/json")
                    .await?;
                let post_body = post_resp.text().into_owned();

                let mp_resp = client::post(format!("{base}/multipart"))
                    .form([("field", "val")])
                    .attach(
                        "note",
                        Attachment::from_data(b"payload".as_slice(), r#"Quarter "4".pdf"#),
                    )
                    .await?;
                let mp_body = mp_resp.text().into_owned();

                let streamed = client::get(format!("{base}/stream")).stream().await?;
                let mut chunks = streamed.chunks();
                let mut streamed_text = String::new();
                while let Some(chunk) = chunks.next().await {
                    let bytes = chunk?;
                    streamed_text.push_str(&String::from_utf8_lossy(&bytes));
                }

                let redir_resp = client::get(format!("{base}/redirect"))
                    .configure_transport(|t| t.redirect(Policy::none()))
                    .await?;
                let redir_status = redir_resp.status().as_u16();

                let auth_resp = client::get("http://reporter:s%40cret@127.0.0.1:18796/auth").await?;
                let auth_body = auth_resp.text().into_owned();

                let see_other_resp = client::post(format!("{base}/see-other"))
                    .header("content-encoding", "gzip")
                    .body("compressed", "application/octet-stream")
                    .await?;
                let see_other_body = see_other_resp.text().into_owned();

                Ok::<_, laravel::Error>(format!(
                    "get={get_status}:{echoed_header}:{echoed_unicode}:{get_body}|post={post_body}|mp={mp_body}|stream={streamed_text}|redir={redir_status}|auth={auth_body}|see={see_other_body}"
                ))
            });
            // D4: live Resend, SES HTTP (SigV4), log mailer, and mail::fake() on Cloudflare Workers.
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            route.get("/mail-roundtrip", || async {
                use laravel::mail::{self, Attachment, Message};

                let resend_sent = mail::mailer("resend")
                    .to("worker@example.com")
                    .send(
                        Message::new()
                            .subject("Workers Resend")
                            .text("Hi from workerd")
                            .attach(Attachment::from_bytes(b"att".to_vec(), "hi.txt")),
                    )
                    .await?;
                let ses_sent = mail::mailer("ses")
                    .to("worker@example.com")
                    .send(
                        Message::new()
                            .subject("Workers SES")
                            .html("<p>Hi from SES HTTP</p>")
                            .text("Hi from SES HTTP")
                            .attach(Attachment::from_bytes(b"ses-att".to_vec(), "ses.txt")),
                    )
                    .await?;
                let log_sent = mail::mailer("log")
                    .to("worker@example.com")
                    .send(Message::new().subject("Log").text("Logged"))
                    .await?;

                let fake = mail::fake();
                mail::to("fake@example.com")
                    .send(Message::new().subject("Fake").text("Recorded"))
                    .await?;
                fake.assert_sent_times::<Message>(1);

                Ok::<_, laravel::Error>(format!(
                    "resend={}|ses={}|log={}|fake=1",
                    resend_sent.id().unwrap_or("none"),
                    ses_sent.id().unwrap_or("none"),
                    if log_sent.id().is_none() { "ok" } else { "unexpected" },
                ))
            });
            // D7: events, durable workflows (laravel_rt Instant/interval_at/timeout), and feature
            // flags live inside Cloudflare Workers (workerd).
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            route.get("/d7-roundtrip", || async {
                use laravel::event::{self, Event};
                use laravel::feature::{self, flag};
                use laravel::queue::Queueable;
                use laravel::workflow::{self, Run, Status, workflow};

                #[derive(Event, Clone)]
                struct WorkersPing;

                #[derive(Queueable)]
                struct WorkersFlow {
                    seed: u32,
                }

                #[workflow(name = "workers.d7.flow", queue = "default")]
                impl WorkersFlow {
                    async fn handle(self, run: &Run) -> laravel::Result<u32> {
                        let doubled = run
                            .step("double", async { Ok::<_, laravel::Error>(self.seed * 2) })
                            .await?;
                        let bonus = run
                            .wait_for::<u32>(format!("workers.bonus.{}", self.seed))
                            .await?;
                        Ok(doubled + bonus)
                    }
                }

                #[flag]
                async fn workers_d7_flag() -> bool {
                    false
                }

                // 1. Events + fake
                let ev_fake = event::fake();
                WorkersPing.dispatch().await?;
                ev_fake.assert_dispatched::<WorkersPing>();
                drop(ev_fake);

                // 2. Workflow: start -> advance (runs step & suspends) -> resume -> complete
                // (exercises laravel_rt::Instant + laravel_rt::interval_at in workerd).
                let run_id = WorkersFlow { seed: 21 }.start().await?;
                workflow::resume("workers.bonus.21", 8_u32).await?;
                let info = workflow::find(run_id).await?;
                let workflow_ok = info
                    .as_ref()
                    .is_some_and(|r| r.status() == Status::Completed && r.output::<u32>().ok().flatten() == Some(50));

                // 3. Feature flags: default -> activate -> deactivate -> forget
                let initially_inactive = !feature::active(workers_d7_flag).await?;
                feature::activate(workers_d7_flag).await?;
                let now_active = feature::active(workers_d7_flag).await?;
                feature::forget(workers_d7_flag).await?;
                let feature_ok = initially_inactive && now_active;

                Ok::<_, laravel::Error>(format!(
                    "event=ok|workflow={}|feature={}",
                    if workflow_ok { "ok" } else { "fail" },
                    if feature_ok { "ok" } else { "fail" },
                ))
            });
            // The fixture manifest allows `127.0.0.1:55436` over HTTP, `localhost:55436` over TCP and
            // PostgreSQL on `localhost`, and no other port; `scripts/test-wasi-app.sh` serves 55436 and
            // 55437. The framework's client speaks HTTP over `wasi:sockets`, not `wasi:http`, so the
            // host checks these as sockets: a name's lookup grants its entries' ports whatever their
            // scheme, and `http-name-listed` connects through the `tcp://` entry. The scheme check on
            // `wasi:http` requests is covered by `host/core`'s tests.
            for (path, url) in [
                ("/reach/listed", "http://127.0.0.1:55436/"),
                ("/reach/unlisted", "http://127.0.0.1:55437/"),
                ("/reach/http-name-listed", "http://localhost:55436/"),
                ("/reach/http-name-unlisted-port", "http://localhost:55437/"),
            ] {
                route.get(path, move || async move {
                    match laravel::http::client::get(url).await {
                        Ok(response) => format!("status={}", response.status()),
                        Err(_) => "no connection".to_owned(),
                    }
                });
            }
            // The guest resolves the name itself, through `wasi:sockets/ip-name-lookup`.
            for (path, name) in [
                ("/reach/name-listed", "localhost:55436"),
                ("/reach/name-unlisted-port", "localhost:55437"),
                ("/reach/name-unlisted", "example.com:80"),
            ] {
                route.get(path, move || async move {
                    use std::net::ToSocketAddrs;
                    let Ok(addresses) = name.to_socket_addrs() else {
                        return "unresolved".to_owned();
                    };
                    let addresses: Vec<_> = addresses.collect();
                    match std::net::TcpStream::connect(&addresses[..]) {
                        Ok(_) => "connected".to_owned(),
                        Err(_) => "no connection".to_owned(),
                    }
                });
            }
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
            // The guest opens the connection to PostgreSQL itself, over the sockets its host grants.
            #[cfg(target_os = "wasi")]
            route.get("/db", database);
            #[cfg(target_os = "wasi")]
            route.post("/triggers/setup", triggers::setup);
            #[cfg(target_os = "wasi")]
            route.get("/triggers/status", triggers::status);
            #[cfg(target_os = "wasi")]
            route.get("/db/verified", || async {
                let one = laravel::db::connection("verified")?
                    .query("SELECT 1")
                    .scalar::<i32>()
                    .await?;
                laravel::Result::<String>::Ok(format!("{one:?}"))
            });
            // An upload is held in memory where there's no directory for a temporary file.
            route.post("/upload", upload);
            route
                .post(
                    "/small",
                    |body: String| async move { body.len().to_string() },
                )
                .middleware(LimitBody::bytes(1024));
            // The second event comes after a keep-alive comment: the stream is idle for longer than
            // its keep-alive interval.
            route.get("/events", || async {
                EventStream::channel(async |sse| {
                    sse.send("first").await?;
                    laravel::task::sleep(Duration::from_millis(700)).await;
                    sse.send(Event::new("done", "second")).await?;
                    Ok(())
                })
                .keep_alive(Duration::from_millis(250))
            });
        });
    }
}

/// A table made, written and read in one transaction, and the server's word on whether the connection is
/// encrypted.
#[cfg(target_os = "wasi")]
async fn database() -> laravel::Result<String> {
    let connection = laravel::db::default_connection()?;
    let sum = connection
        .transaction(async |transaction| {
            transaction
                .query("CREATE TEMPORARY TABLE visits (amount BIGINT NOT NULL) ON COMMIT DROP")
                .statement()
                .await?;
            transaction
                .query("INSERT INTO visits (amount) VALUES ($1), ($2)")
                .bind(40_i64)
                .bind(2_i64)
                .statement()
                .await?;
            transaction
                .query("SELECT SUM(amount)::BIGINT FROM visits")
                .scalar::<i64>()
                .await
        })
        .await?
        .unwrap_or_default();
    let encrypted = connection
        .query("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()")
        .scalar::<bool>()
        .await?
        .unwrap_or_default();

    Ok(format!("sum={sum} encrypted={encrypted}"))
}

async fn upload(form: Valid<Upload>) -> laravel::Result<String> {
    let contents = form.file.bytes().await?;
    Ok(format!(
        "name={} size={} type={} first={} note={}",
        form.file.client_name(),
        form.file.size(),
        form.file.content_type().unwrap_or("unknown"),
        contents.first().copied().unwrap_or_default(),
        form.note,
    ))
}

#[derive(serde::Deserialize, Validate)]
#[validate(anyone)]
struct Upload {
    #[validate(required)]
    file: UploadedFile,
    #[validate(required)]
    note: String,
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

#[cfg(feature = "host-blob")]
fn storage_routes(route: &mut Router) {
    use laravel::routing::Params;
    use laravel::storage;

    route.put(
        "/files/{*path}",
        |Params(path): Params<String>, body: String| async move {
            storage::disk("uploads")?.put(&path, body).await?;
            laravel::Result::<String>::Ok(format!("stored {path}"))
        },
    );
    route.get(
        "/files/{*path}",
        |Params(path): Params<String>| async move {
            let disk = storage::disk("uploads")?;
            if !disk.exists(&path).await? {
                return laravel::Result::<String>::Ok("missing".to_owned());
            }
            let contents = disk.get(&path).await?;
            let kind = disk.mime_type(&path).await?.unwrap_or_default();
            Ok(format!("{} ({kind})", String::from_utf8_lossy(&contents)))
        },
    );
    route.delete(
        "/files/{*path}",
        |Params(path): Params<String>| async move {
            storage::disk("uploads")?.delete(&path).await?;
            laravel::Result::<String>::Ok(format!("deleted {path}"))
        },
    );
    route.delete(
        "/directories/{*path}",
        |Params(path): Params<String>| async move {
            storage::disk("uploads")?.delete_directory(&path).await?;
            laravel::Result::<String>::Ok(format!("deleted {path}/"))
        },
    );
    // A copy, then a move of the copy: the original stays, the copy ends up renamed.
    route.post("/shuffle", || async {
        let disk = storage::disk("uploads")?;
        disk.copy("notes/a.txt", "archive/a.txt").await?;
        disk.move_to("archive/a.txt", "archive/b.txt").await?;
        laravel::Result::<String>::Ok(format!(
            "original={} copy={} moved={}",
            disk.exists("notes/a.txt").await?,
            disk.exists("archive/a.txt").await?,
            disk.exists("archive/b.txt").await?
        ))
    });
    // A move onto the same file must fail and keep it: through a second manager's handle to the
    // disk, and through `mirror`, a second disk on the same directory or bucket.
    route.post("/alias-move", || async {
        let disk = storage::disk("uploads")?;
        disk.put("reports/q1.csv", "q1").await?;
        let manager = storage::StorageManager::new(
            &laravel::config::filesystems::Filesystems::default(),
            std::path::Path::new("."),
        );
        let mut outcomes = Vec::new();
        for alias in [manager.disk("uploads")?, storage::disk("mirror")?] {
            let refused = disk.move_to_disk(&alias, "reports/q1.csv").await.is_err();
            outcomes.push(format!("refused={refused}"));
        }
        let kept = disk.get("reports/q1.csv").await?;
        disk.delete_directory("reports").await?;
        laravel::Result::<String>::Ok(format!(
            "{} kept={}",
            outcomes.join(" "),
            String::from_utf8_lossy(&kept)
        ))
    });
    route.get("/too-large", || async {
        match storage::disk("uploads")?
            .get_with_limit("notes/a.txt", 2)
            .await
        {
            Ok(_) => laravel::Result::<String>::Ok("read past the limit".to_owned()),
            Err(error) if error.is::<storage::TooLarge>() => Ok("too large".to_owned()),
            Err(error) => Err(error),
        }
    });
    route.get("/listing", || async {
        use laravel::stream::TryStreamExt as _;

        let disk = storage::disk("uploads")?;
        let files: Vec<String> = disk.all_files("").try_collect().await?;
        let directories: Vec<String> = disk.directories("").try_collect().await?;
        laravel::Result::<String>::Ok(format!(
            "files={} directories={}",
            files.join(","),
            directories.join(",")
        ))
    });
    route.get("/escape", || async {
        match storage::disk("uploads")?.get("../laravel.toml").await {
            Ok(_) => laravel::Result::<String>::Ok("read outside the disk".to_owned()),
            Err(error) if error.is::<storage::InvalidPath>() => Ok("refused".to_owned()),
            Err(error) => Err(error),
        }
    });
    route.get("/unbound-disk", || async {
        match storage::disk("nowhere") {
            Ok(_) => "opened".to_owned(),
            Err(_) => "no such disk".to_owned(),
        }
    });
}

laravel::main!(configure());
