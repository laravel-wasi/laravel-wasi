use laravel::Application;
use laravel::config::Env;
use laravel::http::Json;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Number, Rule, Rules, Valid, Validate, ValidationError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::support::Invalid;

fn bound(value: &Value) -> Number {
    if let Some(text) = value.as_str() {
        return text
            .parse::<i128>()
            .map(Number::from)
            .or_else(|_| text.parse::<u128>().map(Number::from))
            .unwrap();
    }
    if let Some(value) = value.as_i64() {
        return value.into();
    }
    if let Some(value) = value.as_u64() {
        return value.into();
    }
    value.as_f64().unwrap().into()
}

#[tokio::test]
async fn numeric_rules_and_messages_match_classic() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!("fixtures/validation-numeric.json")).unwrap();
    let mut failures = Vec::new();
    for fixture in fixtures {
        let args = &fixture["args"];
        let rule = match fixture["rule"].as_str().unwrap() {
            "min_value" => Rule::min_value(bound(&args[0])),
            "max_value" => Rule::max_value(bound(&args[0])),
            "between" => Rule::between(bound(&args[0]), bound(&args[1])),
            _ => unreachable!(),
        };
        let mut rules = Rules::new().field("quantity", [rule]).label("quantity", "Quantity");
        if fixture["nullable"] == true {
            rules = rules.nullable("quantity");
        }
        let actual = match rules.validate(fixture["input"].as_object().unwrap()).await {
            Ok(()) => json!({}),
            Err(error) => serde_json::to_value(error.invalid().errors()).unwrap(),
        };
        if actual != fixture["errors"] {
            failures.push(format!(
                "{} {args} {}: {actual} != {}",
                fixture["rule"], fixture["input"], fixture["errors"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[validate(anyone)]
struct Order {
    #[validate(required, min_value(1), max_value(100), label = "order quantity")]
    quantity: u32,
    #[validate(between(0.0, 5.0))]
    rating: Option<f64>,
    #[validate(min_value(-5), max_value(5))]
    adjustment: Option<i64>,
    #[validate(min_value(9007199254740993), max_value(18446744073709551615))]
    serial: u64,
    #[serde(default)]
    #[validate(
        each(bail, between(-0.5, 1.5).message("Measurement :position must be between :min and :max.")).label("measurement")
    )]
    measurements: Vec<Option<f64>>,
}

#[derive(Deserialize, Validate)]
#[validate(anyone)]
struct Extremes {
    #[validate(between(-170141183460469231731687303715884105728, 170141183460469231731687303715884105727))]
    signed: i128,
    #[validate(min_value(340282366920938463463374607431768211455))]
    unsigned: u128,
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/orders", |Valid(input): Valid<Order>| async { Json(input) });
                route.post("/extremes", |Valid(input): Valid<Extremes>| async move {
                    Json(json!({"signed": input.signed.to_string(), "unsigned": input.unsigned.to_string()}))
                });
            });
        })
        .create()
}

#[tokio::test]
async fn bounds_accept_inclusive_json_and_form_values_without_losing_large_integers() {
    let app = app();
    let input = json!({"quantity": 1, "rating": 5.0, "adjustment": -5, "serial": u64::MAX,
        "measurements": [null, -0.5, 1.5]});
    let response = app.post("/api/orders").json(&input).await;
    response.assert_ok();
    assert_eq!(response.json(), input);

    let response = app
        .post("/api/orders")
        .form([
            ("quantity", "100"),
            ("rating", "0"),
            ("adjustment", "5"),
            ("serial", "9007199254740993"),
            ("measurements[7]", "1.5"),
        ])
        .await;
    response.assert_ok();
    assert_eq!(response.json()["serial"], json!(9007199254740993_u64));
    assert_eq!(response.json()["measurements"], json!([1.5]));

    let response = app
        .post("/api/extremes")
        .form([
            ("signed", "-170141183460469231731687303715884105728"),
            ("unsigned", "340282366920938463463374607431768211455"),
        ])
        .await;
    response.assert_ok();
    assert_eq!(response.json()["signed"], i128::MIN.to_string());
    assert_eq!(response.json()["unsigned"], u128::MAX.to_string());
}

#[tokio::test]
async fn bounds_fail_with_default_messages_and_custom_sparse_entry_messages() {
    let app = app();
    let response = app
        .post("/api/orders")
        .json(
            json!({"quantity": 0, "rating": 5.1, "adjustment": -6, "serial": 9007199254740992_u64,
            "measurements": [null, "NaN", 2.0]}),
        )
        .await;
    response.assert_status(422);
    response.assert_nothing_reported();
    assert_eq!(
        response.json()["errors"],
        json!({
            "quantity": ["The order quantity field must be at least 1."],
            "rating": ["The rating field must be between 0 and 5."],
            "adjustment": ["The adjustment field must be at least -5."],
            "serial": ["The serial field must be at least 9007199254740993."],
            "measurements.1": ["The measurement field must be a number."],
            "measurements.2": ["Measurement 3 must be between -0.5 and 1.5."]
        })
    );

    let response = app
        .post("/api/orders")
        .form([
            ("quantity", "101"),
            ("serial", "9007199254740993"),
            ("measurements[7]", "2"),
        ])
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "quantity": ["The order quantity field must not be greater than 100."],
            "measurements.7": ["Measurement 8 must be between -0.5 and 1.5."]
        })
    );
}

#[tokio::test]
async fn bounds_do_not_replace_integer_type_checks_and_required_nullability() {
    let app = app();
    let response = app
        .post("/api/orders")
        .json(json!({"quantity": 1.5, "serial": 9007199254740993_u64}))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({"quantity": ["The order quantity field must be an integer."]})
    );
    let response = app
        .post("/api/orders")
        .json(json!({"quantity": null, "rating": null, "serial": 9007199254740993_u64}))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({"quantity": ["The order quantity field is required."]})
    );
}

#[tokio::test]
async fn decimal_comparisons_preserve_fractional_digits_and_scientific_notation() {
    for (value, min, max, valid) in [
        ("9007199254740993.0", 9007199254740993_u64, 9007199254740993_u64, true),
        ("9.007199254740993e15", 9007199254740993, 9007199254740993, true),
        (
            "9007199254740992.999999999999999999",
            9007199254740993,
            9007199254740993,
            false,
        ),
        (
            "9007199254740993.000000000000000001",
            9007199254740993,
            9007199254740993,
            false,
        ),
    ] {
        let input = json!({"value": value});
        assert_eq!(
            Rules::new()
                .field("value", [Rule::between(min, max)])
                .validate(input.as_object().unwrap())
                .await
                .is_ok(),
            valid,
            "{value}"
        );
    }
    let input = json!({"value": "1e-1000000"});
    Rules::new()
        .field("value", [Rule::min_value(0), Rule::max_value(0.1)])
        .validate(input.as_object().unwrap())
        .await
        .unwrap();
    let input = json!({"value": "-0.0000e1000000"});
    Rules::new()
        .field("value", [Rule::between(0, 0)])
        .validate(input.as_object().unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn manual_bounds_reject_nonfinite_limits_and_reversed_intervals_without_panicking() {
    let input = json!({"value": 5});
    for rule in [
        Rule::min_value(f64::NAN),
        Rule::max_value(f64::INFINITY),
        Rule::between(10, 1),
    ] {
        let error = Rules::new()
            .field("value", [rule])
            .validate(input.as_object().unwrap())
            .await
            .unwrap_err();
        assert!(matches!(error, ValidationError::Invalid(_)));
    }
}

#[tokio::test]
async fn manual_bound_messages_keep_their_rule_keys_and_literal_parameters() {
    let input = json!({"lower": 1, "upper": 1, "shape": "text"});
    let error = Rules::new()
        .field("lower", [Rule::min_value(1.5).message("Minimum :min.")])
        .field("upper", [Rule::max_value(0.5).message("Maximum :max.")])
        .field("shape", [Rule::between(0, 5)])
        .invalid("shape", "Please enter a number.")
        .validate(input.as_object().unwrap())
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error.invalid().errors()).unwrap(),
        json!({"lower": ["Minimum 1.5."], "upper": ["Maximum 0.5."], "shape": ["Please enter a number."]})
    );
}
