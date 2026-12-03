#![cfg(feature = "minijinja")]

use laravel::Application;
use laravel::feature::ShareFeatures;
use laravel::testing::MakesHttpRequests;
use laravel::view::view;

use crate::feature::{Customer, configure, customer};
use crate::support::TempDir;

const BANNER: (&str, &str) = (
    "resources/views/banner.html",
    r#"{% if feature("early_access") %}early {% endif %}{% if feature("checkout-color") == "tart-orange" %}orange {% endif %}{% if feature("welcome_tour") %}tour {% endif %}{% if feature("read_only") %}read-only{% endif %}"#,
);

const TYPO: (&str, &str) = ("resources/views/typo.html", r#"{{ feature("early_acces") }}"#);

const DASHED: (&str, &str) = ("resources/views/dashed.html", r#"{{ feature("early-access") }}"#);

const TEAM: (&str, &str) = ("resources/views/team.html", r#"{{ feature("billing_v2") }}"#);

const LIMIT: (&str, &str) = ("resources/views/limit.html", r#"{{ feature("upload-limit") + 1 }}"#);

fn app(root: &TempDir) -> Application {
    configure()
        .with_env("APP_BASE_PATH", root.to_str().unwrap())
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(ShareFeatures::<Customer>::new());
            });
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/banner", || async { view("banner", ()) });
                route.get("/typo", || async { view("typo", ()) });
                route.get("/dashed", || async { view("dashed", ()) });
                route.get("/team", || async { view("team", ()) });
                route.get("/limit", || async { view("limit", ()) });
            });
            routing.api(|route| {
                route.get("/banner", || async { view("banner", ()) });
            });
        })
        .create()
}

fn views() -> TempDir {
    TempDir::with_files("feature-templates", &[BANNER, TYPO, DASHED, TEAM, LIMIT])
}

#[tokio::test]
async fn templates_read_the_users_and_application_wide_flags() {
    let root = views();
    let app = app(&root);

    let early = app.get("/banner").acting_as(&customer(1)).await;
    early.assert_ok();
    assert_eq!(early.text(), "early orange read-only");

    let regular = app.get("/banner").acting_as(&customer(2)).await;
    assert_eq!(regular.text(), "read-only");

    let guest = app.get("/banner").await;
    assert_eq!(guest.text(), "tour read-only", "guest-aware flags run for guests");
}

#[tokio::test]
async fn a_flag_with_a_numeric_value_is_a_number_in_a_template() {
    let root = views();

    let limit = app(&root).get("/limit").await;

    limit.assert_ok();
    assert_eq!(limit.text(), "26");
}

#[tokio::test]
async fn a_flag_the_application_doesnt_define_fails_the_render() {
    let root = views();
    let app = app(&root);

    app.get("/typo")
        .acting_as(&customer(1))
        .await
        .assert_status(500)
        .assert_see("unknown flag `early_acces`")
        .assert_dont_see("did you mean");
    app.get("/dashed")
        .acting_as(&customer(1))
        .await
        .assert_status(500)
        .assert_see("unknown flag `early-access`, did you mean `early_access`?");
    app.get("/team")
        .acting_as(&customer(1))
        .await
        .assert_status(500)
        .assert_see("the `billing_v2` flag isn't shared");
}

#[tokio::test]
async fn feature_without_share_features_names_the_middleware() {
    let root = views();

    app(&root)
        .get("/api/banner")
        .await
        .assert_status(500)
        .assert_see("add `ShareFeatures::<User>::new()` to the `web` group");
}
