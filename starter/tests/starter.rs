use laravel::testing::prelude::*;

#[laravel::test]
async fn welcome_and_health_routes_render(app: Application) {
    app.get("/").await.assert_ok();
    app.get("/up").await.assert_ok();
    app.get("/api/health").await.assert_ok().assert_see("ok");
}

#[laravel::test]
async fn guest_cannot_access_dashboard(app: Application) {
    app.get("/dashboard").await.assert_unauthorized();
    app.get("/login").await.assert_ok();
    app.get("/register").await.assert_ok();
}

#[laravel::test]
async fn register_login_logout_and_post_crud(app: Application) {
    let mail = laravel::mail::fake();
    let reg = app
        .post("/register")
        .json(json!({
            "name": "Ada Lovelace",
            "email": "ada@example.com",
            "password": "secret-password",
        }))
        .await;
    reg.assert_redirect();
    assert_eq!(reg.header("location"), Some("/dashboard"));
    mail.assert_sent_times::<laravel::mail::Message>(1);
    drop(mail);

    app.get("/dashboard")
        .with_cookies_from(&reg)
        .await
        .assert_ok();

    let created = app
        .post("/posts")
        .with_cookies_from(&reg)
        .json(json!({
            "title": "First post",
            "body": "Hello from Laravel WASI",
        }))
        .await;
    created.assert_created();
    let id = created.json()["id"].as_i64().expect("post id");

    app.get("/posts").await.assert_ok();

    app.get(format!("/posts/{id}"))
        .await
        .assert_ok()
        .assert_json(json!({ "title": "First post" }));

    app.put(format!("/posts/{id}"))
        .with_cookies_from(&reg)
        .json(json!({
            "title": "Updated post",
            "body": "Edited body",
        }))
        .await
        .assert_ok()
        .assert_json(json!({ "title": "Updated post" }));

    app.delete(format!("/posts/{id}"))
        .with_cookies_from(&reg)
        .await
        .assert_no_content();

    let logged_out = app.post("/logout").with_cookies_from(&reg).await;
    logged_out.assert_redirect();
    assert_eq!(logged_out.header("location"), Some("/"));

    app.get("/dashboard")
        .with_cookies_from(&logged_out)
        .await
        .assert_unauthorized();

    let logged_in = app
        .post("/login")
        .json(json!({
            "email": "ada@example.com",
            "password": "secret-password",
        }))
        .await;
    logged_in.assert_redirect();
    assert_eq!(logged_in.header("location"), Some("/dashboard"));

    app.get("/dashboard")
        .with_cookies_from(&logged_in)
        .await
        .assert_ok();
}

#[laravel::test]
async fn registering_a_taken_email_is_a_validation_error(app: Application) {
    let form = json!({
        "name": "Ada Lovelace",
        "email": "ada@example.com",
        "password": "secret-password",
    });
    app.post("/register")
        .json(form.clone())
        .await
        .assert_redirect();

    // The same address in another case is the same account.
    let mut again = form;
    again["email"] = json!("Ada@Example.com");
    app.post("/register")
        .json(again)
        .await
        .assert_status(422)
        .assert_invalid(&["email"]);
    app.assert_database_count("users", 1).await;
}

#[laravel::test]
async fn the_default_seeder_creates_the_demo_user_in_testing(app: Application) {
    app.seed(app::seeders::database).await;
    app.assert_database_has("users", json!({ "email": "test@example.com" }))
        .await;
    app.assert_database_count("posts", 1).await;
}

#[test]
fn the_committed_frontend_build_includes_styles() {
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("../public/build/manifest.json")).unwrap();
    let entry = manifest
        .get("resources/js/app.tsx")
        .expect("starter Vite entry");
    let script = entry.get("file").and_then(|v| v.as_str()).unwrap();
    assert!(script.ends_with(".js"));
    assert!(entry.get("isEntry").and_then(|v| v.as_bool()).unwrap());
    let styles = entry
        .get("css")
        .and_then(|v| v.as_array())
        .expect("starter Vite entry CSS");
    assert!(!styles.is_empty(), "the starter entry must link its CSS");

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("public/build");
    for asset in styles.iter().filter_map(|v| v.as_str()).chain([script]) {
        assert!(
            root.join(asset).is_file(),
            "committed Vite asset `{asset}` is missing"
        );
    }
}
