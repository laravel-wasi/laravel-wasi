use std::future::Future;
use std::pin::Pin;
use std::time::Instant;

use http::{Method, StatusCode};

use crate::http_client::HttpClient;
use crate::report::{CaseResult, CaseStatus};

type CaseFn = fn(HttpClient) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

pub struct ConformanceCase {
    pub id: &'static str,
    pub run: CaseFn,
}

impl std::fmt::Debug for ConformanceCase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConformanceCase")
            .field("id", &self.id)
            .finish()
    }
}

pub fn cases() -> Vec<ConformanceCase> {
    vec![
        ConformanceCase {
            id: "root_text",
            run: case_root_text,
        },
        ConformanceCase {
            id: "health_up",
            run: case_health_up,
        },
        ConformanceCase {
            id: "json_response",
            run: case_json_response,
        },
        ConformanceCase {
            id: "route_params",
            run: case_route_params,
        },
        ConformanceCase {
            id: "query_parsing",
            run: case_query_parsing,
        },
        ConformanceCase {
            id: "post_json_echo",
            run: case_post_json_echo,
        },
        ConformanceCase {
            id: "validation_reject",
            run: case_validation_reject,
        },
        ConformanceCase {
            id: "validation_accept",
            run: case_validation_accept,
        },
        ConformanceCase {
            id: "headers_echo",
            run: case_headers_echo,
        },
        ConformanceCase {
            id: "custom_status_418",
            run: case_custom_status_418,
        },
        ConformanceCase {
            id: "not_found_404",
            run: case_not_found_404,
        },
        ConformanceCase {
            id: "session_cookie_roundtrip",
            run: case_session_cookie_roundtrip,
        },
        ConformanceCase {
            id: "view_minijinja",
            run: case_view_minijinja,
        },
        ConformanceCase {
            id: "cache_roundtrip",
            run: case_cache_roundtrip,
        },
        ConformanceCase {
            id: "redirect_302",
            run: case_redirect_302,
        },
        ConformanceCase {
            id: "database_wasi_memory",
            run: case_database_wasi_memory,
        },
        ConformanceCase {
            id: "rate_limit_and_cache_wasi",
            run: case_rate_limit_and_cache_wasi,
        },
        ConformanceCase {
            id: "queue_wasi",
            run: case_queue_wasi,
        },
        ConformanceCase {
            id: "schedule_wasi",
            run: case_schedule_wasi,
        },
        ConformanceCase {
            id: "http_client_wasi",
            run: case_http_client_wasi,
        },
        ConformanceCase {
            id: "mail_wasi",
            run: case_mail_wasi,
        },
        ConformanceCase {
            id: "events_workflow_feature_wasi",
            run: case_events_workflow_feature_wasi,
        },
        ConformanceCase {
            id: "storage_wasi",
            run: case_storage_wasi,
        },
    ]
}

pub fn case_ids() -> Vec<&'static str> {
    cases().into_iter().map(|c| c.id).collect()
}

pub async fn run_all(base_url: &str) -> Vec<CaseResult> {
    let client = HttpClient::new(base_url);
    let mut results = Vec::new();
    for case in cases() {
        let start = Instant::now();
        let outcome = (case.run)(client.clone()).await;
        let duration_ms = start.elapsed().as_millis() as u64;
        match outcome {
            Ok(()) => results.push(CaseResult {
                id: case.id.to_string(),
                status: CaseStatus::Pass,
                duration_ms,
                message: None,
            }),
            Err(err) => results.push(CaseResult {
                id: case.id.to_string(),
                status: CaseStatus::Fail,
                duration_ms,
                message: Some(err),
            }),
        }
    }
    results
}

fn expect_status(actual: StatusCode, expected: StatusCode, body: &str) -> Result<(), String> {
    if actual != expected {
        return Err(format!("expected status {expected}, got {actual}: {body}"));
    }
    Ok(())
}

fn case_root_text(client: HttpClient) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/").await?;
        let text = resp.text();
        expect_status(resp.status, StatusCode::OK, &text)?;
        if !text.contains("laravel-wasi conformance") {
            return Err(format!("unexpected root body: {text}"));
        }
        Ok(())
    })
}

fn case_health_up(client: HttpClient) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/up").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())
    })
}

fn case_json_response(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/json").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["status"] != "ok" {
            return Err(format!("expected status=ok, got {json}"));
        }
        Ok(())
    })
}

fn case_route_params(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/params/wasi").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["greeting"] != "hello, wasi" {
            return Err(format!("unexpected greeting JSON: {json}"));
        }
        Ok(())
    })
}

fn case_query_parsing(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/query?a=hello&b=42").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["a"] != "hello" || json["b"] != 42 {
            return Err(format!("unexpected query JSON: {json}"));
        }
        Ok(())
    })
}

fn case_post_json_echo(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client
            .post_json("/api/echo", &serde_json::json!({ "message": "ping-pong" }))
            .await?;
        expect_status(resp.status, StatusCode::CREATED, &resp.text())?;
        let json = resp.json()?;
        if json["echo"] != "ping-pong" {
            return Err(format!("unexpected echo JSON: {json}"));
        }
        Ok(())
    })
}

fn case_validation_reject(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client
            .post_json(
                "/api/validate",
                &serde_json::json!({ "name": "a", "email": "not-an-email" }),
            )
            .await?;
        expect_status(resp.status, StatusCode::UNPROCESSABLE_ENTITY, &resp.text())
    })
}

fn case_validation_accept(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client
            .post_json(
                "/api/validate",
                &serde_json::json!({ "name": "Ada", "email": "ada@example.com" }),
            )
            .await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["valid"] != true || json["email"] != "ada@example.com" {
            return Err(format!("unexpected validated JSON: {json}"));
        }
        Ok(())
    })
}

fn case_headers_echo(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client
            .get_with_headers("/headers", &[("x-conformance-id", "trace-123")])
            .await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        if resp.header("x-conformance-echo") != Some("trace-123") {
            return Err(format!(
                "missing or mismatched x-conformance-echo header: {:?}",
                resp.header("x-conformance-echo")
            ));
        }
        let json = resp.json()?;
        if json["echo"] != "trace-123" {
            return Err(format!("unexpected headers JSON: {json}"));
        }
        Ok(())
    })
}

fn case_custom_status_418(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/status/418").await?;
        expect_status(resp.status, StatusCode::IM_A_TEAPOT, &resp.text())
    })
}

fn case_not_found_404(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/definitely-missing-route").await?;
        expect_status(resp.status, StatusCode::NOT_FOUND, &resp.text())
    })
}

fn case_session_cookie_roundtrip(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let set = client.get("/session/set?value=persisted-ok").await?;
        expect_status(set.status, StatusCode::OK, &set.text())?;
        let cookie = set
            .cookie_header()
            .ok_or_else(|| "expected Set-Cookie header from /session/set".to_string())?;

        let get = client
            .get_with_headers("/session/get", &[("cookie", &cookie)])
            .await?;
        expect_status(get.status, StatusCode::OK, &get.text())?;
        let json = get.json()?;
        if json["value"] != "persisted-ok" {
            return Err(format!("expected session value persisted-ok, got {json}"));
        }
        Ok(())
    })
}

fn case_view_minijinja(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/view").await?;
        let text = resp.text();
        expect_status(resp.status, StatusCode::OK, &text)?;
        if !text.contains("<h1>Conformance: Laravel WASI</h1>") {
            return Err(format!("unexpected rendered view: {text}"));
        }
        Ok(())
    })
}

fn case_cache_roundtrip(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/cache/roundtrip").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["hit"] != true || json["value"] != "cached" {
            return Err(format!("unexpected cache roundtrip JSON: {json}"));
        }
        Ok(())
    })
}

fn case_redirect_302(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client
            .send(Method::POST, "/api/redirect", &[], None)
            .await?;
        expect_status(resp.status, StatusCode::FOUND, &resp.text())?;
        let location = resp.header("location").unwrap_or("");
        if !location.ends_with("/json") {
            return Err(format!(
                "expected Location ending with /json, got {location:?}"
            ));
        }
        Ok(())
    })
}

fn case_database_wasi_memory(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/db/wasi").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["ok"] != true
            || json["first_id"] != 1
            || json["unique_detected"] != true
            || json["count"] != 2
            || json["names"] != serde_json::json!(["alpha", "beta"])
        {
            return Err(format!("unexpected /db/wasi JSON: {json}"));
        }
        Ok(())
    })
}

fn case_rate_limit_and_cache_wasi(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/rate-limit/wasi").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["ok"] != true
            || json["counter"] != 5
            || json["lock_acquired"] != true
            || json["lock_contended"] != true
            || json["first_remaining"] != 1
            || json["second_remaining"] != 0
            || json["throttled"] != true
            || json["reset_remaining"] != 1
            || json["kv_hit"] != true
            || json["kv_rejects_atomic"] != true
        {
            return Err(format!("unexpected /rate-limit/wasi JSON: {json}"));
        }
        Ok(())
    })
}

fn case_queue_wasi(client: HttpClient) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/queue/wasi").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["ok"] != true
            || json["tick1_processed"] != 1
            || json["tick1_remaining"] != true
            || json["tick2_processed"] != 4
            || json["failed_count"] != 1
            || json["push_acked"] != true
            || json["recorded"] != serde_json::json!(["one", "retry:ok@2", "pushed"])
        {
            return Err(format!("unexpected /queue/wasi JSON: {json}"));
        }
        Ok(())
    })
}

fn case_schedule_wasi(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/schedule/wasi").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["ok"] != true
            || json["tick1_due"] != 1
            || json["tick1_ran"] != 1
            || json["tick2_due"] != 2
            || json["tick2_ran"] != 2
            || json["tick3_ran"] != 1
            || json["tick3_skipped_locked"] != 1
            || json["recorded"]
                != serde_json::json!([
                    "every_minute",
                    "every_minute",
                    "every_minute",
                    "hourly_once"
                ])
        {
            return Err(format!("unexpected /schedule/wasi JSON: {json}"));
        }
        Ok(())
    })
}

fn case_http_client_wasi(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/http/client").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["ok"] != true
            || json["retry_ok"] != true
            || json["uploaded"] != true
            || json["streamed"] != "chunk-a-chunk-b"
            || json["sent_count"] != 4
        {
            return Err(format!("unexpected /http/client JSON: {json}"));
        }
        Ok(())
    })
}

fn case_mail_wasi(client: HttpClient) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/mail/wasi").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["ok"] != true
            || json["log_empty_id"] != true
            || json["resend_id"] != "re_conf_1"
            || json["resend_requests"] != 1
            || json["mail_fake_ok"] != true
            || json["notification_fake_ok"] != true
        {
            return Err(format!("unexpected /mail/wasi JSON: {json}"));
        }
        Ok(())
    })
}

fn case_events_workflow_feature_wasi(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/d7/wasi").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["ok"] != true
            || json["event_fake_ok"] != true
            || json["workflow_output"] != 42
            || json["feature_ok"] != true
        {
            return Err(format!("unexpected /d7/wasi JSON: {json}"));
        }
        Ok(())
    })
}

fn case_storage_wasi(
    client: HttpClient,
) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
    Box::pin(async move {
        let resp = client.get("/storage/wasi").await?;
        expect_status(resp.status, StatusCode::OK, &resp.text())?;
        let json = resp.json()?;
        if json["ok"] != true
            || json["exists"] != true
            || json["body"] != "hello storage"
            || json["moved"] != "hello storage"
            || json["copied_missing"] != true
            || json["dir_gone"] != true
        {
            return Err(format!("unexpected /storage/wasi JSON: {json}"));
        }
        Ok(())
    })
}
