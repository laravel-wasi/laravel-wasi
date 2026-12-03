//! Two features with one stored name stop every application in the binary from booting, so
//! this test has a binary of its own.

use laravel::Application;

mod checkout {
    #[laravel::feature::flag(name = "new-checkout")]
    pub fn redesign() -> bool {
        true
    }
}

mod billing {
    #[laravel::feature::flag(name = "new-checkout")]
    pub fn checkout() -> bool {
        false
    }
}

#[tokio::test]
async fn features_sharing_a_stored_name_stop_the_application_from_booting() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .create();

    let error = app.boot().await.unwrap_err().to_string();

    for expected in [
        "the features `",
        "`feature_names::billing::checkout`",
        "`feature_names::checkout::redesign`",
        "are all named `new-checkout`: give each its own `#[flag(name = \"..\")]`",
    ] {
        assert!(error.contains(expected), "{expected}: {error}");
    }
}
