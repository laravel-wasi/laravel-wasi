use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::config::sms::Telnyx;
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::{ApplicationBuilder, StartupError};
use laravel::http::client;
use laravel::sms::{self, Message};
use laravel::time::ToSpan;
use serde_json::{Value, json};

fn configure() -> ApplicationBuilder {
    Application::configure()
        .replace_env(Env::from_iter([
            ("SMS_SENDER", "telnyx"),
            ("SMS_FROM", "+15555550100"),
            ("TELNYX_KEY", "KEY_TEST"),
        ]))
        .with_config(|config, _| config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc)))
}

fn telnyx_accepts(id: &'static str) -> client::FakeResponse {
    client::response().json(json!({ "data": { "id": id, "type": "SMS" } }))
}

#[tokio::test]
async fn telnyx_receives_the_message_with_its_id_as_the_idempotency_key() {
    configure()
        .create()
        .scope(async || {
            let http = client::fake().with("api.telnyx.com/v2/messages", telnyx_accepts("40317f8e-msg"));

            let sent = sms::to("+1 (555) 555-0123")
                .send("Your sign-in code is 913642")
                .await
                .unwrap();

            assert_eq!(sent.id(), Some("40317f8e-msg"));
            let request = &http.sent()[0];
            assert_eq!(request.header("authorization"), Some("Bearer KEY_TEST"));
            assert_eq!(request.header("idempotency-key").map(str::len), Some(36));
            assert_eq!(
                request.json::<Value>().unwrap(),
                json!({ "to": "+15555550123", "from": "+15555550100", "text": "Your sign-in code is 913642" })
            );
        })
        .await;
}

#[tokio::test]
async fn telnyx_messaging_profiles_send_without_a_from_number() {
    configure()
        .with_config(|config, _| {
            config.sms.from = None;
            config
                .sms
                .add_sender("pool", Telnyx::new("KEY_POOL").messaging_profile_id("profile-1"));
        })
        .create()
        .scope(async || {
            let http = client::fake().with("api.telnyx.com/v2/messages", telnyx_accepts("msg"));

            sms::to("+15555550123").sender("pool").send("Hi").await.unwrap();
            let error = sms::to("+15555550123").send("Hi").await.unwrap_err();

            assert_eq!(
                http.sent()[0].json::<Value>().unwrap(),
                json!({ "to": "+15555550123", "text": "Hi", "messaging_profile_id": "profile-1" })
            );
            assert!(
                error
                    .to_string()
                    .contains("set `SMS_FROM` or `TELNYX_MESSAGING_PROFILE_ID`"),
                "{error}"
            );
            http.assert_sent_count(1);
        })
        .await;
}

#[tokio::test]
async fn a_senders_from_number_wins_over_sms_from_but_not_the_messages() {
    configure()
        .with_config(|config, _| {
            config
                .sms
                .add_sender("alerts", Telnyx::new("KEY_ALERTS").from("+15555550150"));
        })
        .create()
        .scope(async || {
            let sms = sms::fake();

            sms::to("+15555550123").sender("alerts").send("Sender's").await.unwrap();
            sms::to("+15555550123")
                .sender("alerts")
                .send(Message::new("Message's").from("+15555550199"))
                .await
                .unwrap();
            sms::to("+15555550123").send("Default").await.unwrap();

            let from = |text: &str| {
                sms.sent()
                    .into_iter()
                    .find(|sms| sms.text() == text)
                    .unwrap()
                    .from()
                    .map(str::to_owned)
            };
            assert_eq!(from("Sender's").as_deref(), Some("+15555550150"));
            assert_eq!(from("Message's").as_deref(), Some("+15555550199"));
            assert_eq!(from("Default").as_deref(), Some("+15555550100"));
        })
        .await;
}

#[tokio::test]
async fn telnyx_rejections_report_the_providers_detail() {
    configure()
        .create()
        .scope(async || {
            let _http = client::fake().with(
                "api.telnyx.com/v2/messages",
                client::response().status(422).json(json!({
                    "errors": [{ "code": "40310", "title": "Invalid 'to' address", "detail": "The 'to' address is not a valid phone number." }]
                })),
            );

            let error = sms::to("+15555550123").send("Hi").await.unwrap_err();

            assert!(
                error
                    .to_string()
                    .contains("Telnyx rejected the SMS with HTTP 422: The 'to' address is not a valid phone number."),
                "{error}"
            );
        })
        .await;
}

#[tokio::test]
async fn a_missing_telnyx_key_fails_the_send_not_the_startup() {
    configure()
        .with_config(|config, _| {
            config.sms.add_sender("telnyx", Telnyx::new(""));
        })
        .create()
        .scope(async || {
            let http = client::fake();

            let error = sms::to("+15555550123").send("Hi").await.unwrap_err();

            assert!(error.to_string().contains("set `TELNYX_KEY`"), "{error}");
            http.assert_sent_count(0);
        })
        .await;
}

#[tokio::test]
async fn invalid_messages_fail_before_any_sender_runs() {
    configure()
        .create()
        .scope(async || {
            let sms = sms::fake();

            let national = sms::to("555-0123").send("Hi").await.unwrap_err();
            let empty = sms::to("+15555550123").queue("").await.unwrap_err();
            let undefined = sms::to("+15555550123").sender("missing").send("Hi").await.unwrap_err();
            let bad_from = sms::to("+15555550123")
                .send(Message::new("Hi").from("+1555\r\nBcc"))
                .await
                .unwrap_err();

            assert!(national.to_string().contains("must be in E.164 form"), "{national}");
            assert!(empty.to_string().contains("the SMS has no text"), "{empty}");
            assert!(
                undefined.to_string().contains("SMS sender `missing` isn't defined"),
                "{undefined}"
            );
            assert!(
                bad_from.to_string().contains("must be a number or a sender ID"),
                "{bad_from}"
            );
            sms.assert_nothing_sent();
        })
        .await;
}

#[tokio::test]
async fn the_fake_records_checked_messages_and_where_queued_ones_go() {
    configure()
        .with_config(|config, _| config.sms.queue = Some("sms".into()))
        .create()
        .scope(async || {
            let sms = sms::fake();

            sms::to("+1 555 555 0123").send("Sent now").await.unwrap();
            sms::to("+15555550123")
                .queue(Message::new("Queued later").from("ACME"))
                .on_connection("sync")
                .on_queue("priority")
                .delay(5.minutes())
                .await
                .unwrap();
            sms::to("+15555550124").queue("Queued").await.unwrap();

            sms.assert_sent_times(1).assert_queued_times(2);
            sms.assert_sent_where(|sms| {
                sms.to() == "+15555550123" && sms.from() == Some("+15555550100") && sms.text() == "Sent now"
            });
            let queued = sms.queued();
            assert_eq!(
                (queued[0].from(), queued[0].connection(), queued[0].queue()),
                (Some("ACME"), "sync", "priority")
            );
            assert_eq!(queued[0].delay(), 5.minutes());
            assert_eq!((queued[1].connection(), queued[1].queue()), ("database", "sms"));
            assert_eq!(queued[1].delay(), Duration::ZERO);
        })
        .await;
}

#[tokio::test]
async fn queued_messages_are_checked_by_the_caller_and_sent_by_the_worker() {
    configure()
        .with_config(|config, _| config.sms.queue_connection = Some("sync".into()))
        .create()
        .scope(async || {
            let http = client::fake().with("api.telnyx.com/v2/messages", telnyx_accepts("msg"));

            sms::to("+15555550123").queue("Your order shipped.").await.unwrap();

            assert_eq!(http.sent()[0].json::<Value>().unwrap()["text"], "Your order shipped.");
        })
        .await;
}

#[tokio::test]
async fn the_log_sender_is_the_default() {
    Application::configure()
        .replace_env(Env::default())
        .create()
        .scope(async || {
            let http = client::fake();

            let sent = sms::to("+15555550123").send("Hi").await.unwrap();

            assert_eq!(sent.id(), None);
            http.assert_sent_count(0);
        })
        .await;
}

#[test]
fn startup_rejects_an_undefined_default_sender_or_queue_connection() {
    let configure = || Application::configure().replace_env(Env::default());
    let cases: [(ApplicationBuilder, &str); 2] = [
        (
            configure().with_config(|config, _| config.sms.default = "twilio".into()),
            "default SMS sender `twilio` isn't defined",
        ),
        (
            configure().with_config(|config, _| config.sms.queue_connection = Some("missing".into())),
            "SMS queue connection `missing` isn't configured",
        ),
    ];

    for (builder, message) in cases {
        let Err(StartupError::Sms(error)) = builder.try_create() else {
            panic!("expected an SMS startup error containing {message:?}");
        };
        assert!(error.contains(message), "{error:?} doesn't contain {message:?}");
    }
}
