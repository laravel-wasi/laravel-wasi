use laravel::Application;
use laravel::config::Env;
use laravel::http::Json;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Rule, Rules, Valid, Validate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::support::Invalid;

#[tokio::test]
async fn address_rules_match_classic_or_the_documented_policy() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!("fixtures/validation-addresses.json")).unwrap();
    let mut failures = Vec::new();
    for fixture in fixtures {
        let name = fixture["rule"].as_str().unwrap();
        let rule = match name {
            "email" => Rule::email(),
            "url" if fixture["schemes"].as_array().unwrap().is_empty() => Rule::url(["http", "https"]),
            "url" => Rule::url(
                fixture["schemes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap()),
            ),
            _ => unreachable!(),
        };
        let mut rules = Rules::new()
            .field("contact", [rule])
            .label("contact", "Contact address");
        if fixture["nullable"] == true {
            rules = rules.nullable("contact");
        }
        let actual = match rules.validate(fixture["input"].as_object().unwrap()).await {
            Ok(()) => json!({}),
            Err(error) => serde_json::to_value(error.invalid().errors()).unwrap(),
        };
        if actual != fixture["errors"] {
            failures.push(format!(
                "{name} {}: {actual} != {}",
                fixture["input"], fixture["errors"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[validate(anyone)]
struct Contact {
    #[validate(required, email, label = "email address")]
    email: String,
    #[validate(url, label = "home page")]
    website: Option<String>,
    #[validate(required, url("https").message("Use an HTTPS :attribute."))]
    callback: String,
    #[serde(default)]
    #[validate(each(
        required,
        email.message("Contact :position needs a valid :attribute."),
    ).label("contact email"))]
    contacts: Vec<String>,
    #[serde(default)]
    #[validate(each(url("https", "wss").message("Endpoint :position is invalid.")))]
    endpoints: Vec<Option<String>>,
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/contacts", |Valid(input): Valid<Contact>| async { Json(input) });
            });
        })
        .create()
}

#[tokio::test]
async fn valid_json_and_form_addresses_preserve_the_submitted_strings() {
    let app = app();
    let input = json!({
        "email": "Taylor+News@例子.广告",
        "website": "HTTPS://Example.COM:443/a/../b?x=%2f#c",
        "callback": "https://localhost:8000/webhook",
        "contacts": ["用户@example.com", "\"first last\"@example.com"],
        "endpoints": [null, "wss://localhost:9000/socket"]
    });
    let response = app.post("/api/contacts").json(&input).await;
    response.assert_ok();
    assert_eq!(response.json(), input);

    let response = app
        .post("/api/contacts")
        .form([
            ("email", "Taylor+News@Example.COM"),
            ("callback", "https://example.com/webhook"),
            ("contacts[7]", "用户@例子.广告"),
        ])
        .await;
    response.assert_ok();
    assert_eq!(response.json()["email"], "Taylor+News@Example.COM");
    assert_eq!(response.json()["website"], Value::Null);
    assert_eq!(response.json()["contacts"], json!(["用户@例子.广告"]));
}

#[tokio::test]
async fn address_errors_use_classic_wording_labels_and_each_message_keys() {
    let app = app();
    let response = app
        .post("/api/contacts")
        .json(json!({
            "email": "Taylor <taylor@example.com>",
            "website": "https:example.com",
            "callback": "http://example.com",
            "contacts": ["valid@example.com", "not-email"],
            "endpoints": [null, "ftp://example.com"]
        }))
        .await;
    response.assert_status(422);
    response.assert_nothing_reported();
    assert_eq!(
        response.json()["errors"],
        json!({
            "email": ["The email address field must be a valid email address."],
            "website": ["The home page field must be a valid URL."],
            "callback": ["Use an HTTPS callback."],
            "contacts.1": ["Contact 2 needs a valid contact email."],
            "endpoints.1": ["Endpoint 2 is invalid."]
        })
    );

    let response = app
        .post("/api/contacts")
        .form([
            ("email", "valid@example.com"),
            ("callback", "https://example.com"),
            ("contacts[7]", "not-email"),
            ("endpoints[3]", "http://example.com"),
        ])
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "contacts.7": ["Contact 8 needs a valid contact email."],
            "endpoints.3": ["Endpoint 4 is invalid."]
        })
    );
}

#[tokio::test]
async fn manual_url_schemes_are_case_insensitive_and_empty_lists_accept_nothing() {
    let input = json!({"contact": "HTTPS://example.com"});
    Rules::new()
        .field("contact", [Rule::url(["HTTPS"])])
        .validate(input.as_object().unwrap())
        .await
        .unwrap();
    for rule in [Rule::url([] as [&str; 0]), Rule::url(["https://"])] {
        let error = Rules::new()
            .field("contact", [rule])
            .validate(input.as_object().unwrap())
            .await
            .unwrap_err();
        assert_eq!(
            error.invalid().errors()["contact"],
            ["The contact field must be a valid URL."]
        );
    }
}
