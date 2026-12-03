use laravel::Application;
use laravel::config::Env;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Valid, Validate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Deserialize, Serialize, Validate)]
struct Member {
    #[validate(required, max_length(2))]
    name: Option<String>,
    mode: Option<String>,
    #[validate(required_if(mode, "admin"))]
    code: Option<String>,
    phone: Option<String>,
    email: Option<String>,
    #[validate(required_with(phone, email))]
    contact: Option<String>,
    #[validate(prohibited_if(mode, "guest"))]
    secret: Option<String>,
    #[validate(confirmed)]
    password: Option<String>,
    #[validate(each)]
    children: Option<Vec<Member>>,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[validate(anyone)]
struct Members {
    #[validate(each)]
    members: Option<Vec<Member>>,
}

#[derive(Debug, Deserialize, Validate)]
struct Collection {
    #[validate(distinct, each(required))]
    values: Vec<String>,
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
struct Collections {
    #[validate(each)]
    groups: Vec<Collection>,
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/members", |Valid(input): Valid<Members>| async {
                    laravel::http::Json(input)
                });
                route.post("/collections", |Valid(_): Valid<Collections>| async { "ok" });
            });
        })
        .create()
}

#[tokio::test]
async fn nested_rules_match_classic_error_maps_through_an_application() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!("fixtures/validation-nested.json")).unwrap();
    let app = app();
    for fixture in fixtures {
        let response = app.post("/api/members").json(&fixture["input"]).await;
        response.assert_nothing_reported();
        if fixture["errors"].as_object().unwrap().is_empty() {
            response.assert_ok();
        } else {
            response.assert_status(422);
            assert_eq!(response.json()["errors"], fixture["errors"], "{}", fixture["name"]);
        }
    }
}

#[tokio::test]
async fn literal_dotted_keys_cannot_supply_nested_fields_or_confirmation() {
    let response = app()
        .post("/api/members")
        .json(json!({
            "members.0.name":"ok",
            "members.0.code":"present",
            "members.0.password_confirmation":"secret",
            "members":[{"mode":"admin", "password":"secret", "children":[{}]}]
        }))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "members.0.name":["The members.0.name field is required."],
            "members.0.code":["The members.0.code field is required when members.0.mode is admin."],
            "members.0.password":["The members.0.password field confirmation does not match."],
            "members.0.children.0.name":["The members.0.children.0.name field is required."]
        })
    );
}

#[tokio::test]
async fn typed_lists_reject_asterisk_dot_slash_and_empty_keys_at_the_parent() {
    let app = app();
    for key in ["*", "", "0.name", "\\", "1\\"] {
        let input = json!({"members":{"0":{"name":"ok"}, key:{"name":"long"}}});
        let response = app.post("/api/members").json(&input).await;
        response.assert_status(422);
        assert_eq!(
            response.json()["errors"],
            json!({
                "members":["The members field must be an array."]
            }),
            "key: {key:?}"
        );
    }
}

#[tokio::test]
async fn validated_structs_keep_declared_fields_and_omit_other_submitted_keys() {
    let response = app()
        .post("/api/members")
        .json(json!({
            "admin":true,
            "members":[{"name":"ok", "admin":true, "password":"secret", "password_confirmation":"secret"}]
        }))
        .await;
    response.assert_ok();
    assert_eq!(
        response.json(),
        json!({"members":[{
            "name":"ok", "mode":null, "code":null, "phone":null, "email":null, "contact":null,
            "secret":null, "password":"secret", "children":null
        }]})
    );
}

#[tokio::test]
async fn distinct_in_typed_list_items_stays_within_each_items_collection() {
    let app = app();
    app.post("/api/collections")
        .json(json!({"groups":[{"values":["a","b"]}, {"values":["a","b"]}]}))
        .await
        .assert_ok();
    let response = app
        .post("/api/collections")
        .json(json!({"groups":[{"values":["a","a"]}, {"values":["a","b"]}]}))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "groups.0.values":["The groups.0.values field has a duplicate value."]
        })
    );
}
