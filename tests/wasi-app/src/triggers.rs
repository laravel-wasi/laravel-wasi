//! Host-driven queue polling and scheduler trigger smoke routes (`tests/wasi-app`).

use laravel::queue::Queueable;

#[derive(Queueable)]
pub struct HostTriggerJob {
    pub label: String,
}

#[laravel::queue::job(name = "wasi_app.host_trigger")]
impl HostTriggerJob {
    async fn handle(self) -> laravel::Result<()> {
        record_event(&format!("queue:{}", self.label)).await
    }
}

pub fn register_schedule(schedule: &mut laravel::schedule::Schedule) {
    schedule
        .call(|| async {
            let _ = record_event("schedule").await;
        })
        .name("wasi_app_host_trigger")
        .every_minute();
}

async fn ensure_tables() -> laravel::Result<()> {
    let conn = laravel::db::default_connection()?;
    conn.query(
        "CREATE TABLE IF NOT EXISTS trigger_events (
            kind TEXT PRIMARY KEY
        )",
    )
    .statement()
    .await?;
    conn.query(
        "CREATE TABLE IF NOT EXISTS jobs (
            id BIGSERIAL PRIMARY KEY,
            queue TEXT NOT NULL,
            payload TEXT NOT NULL,
            attempts SMALLINT NOT NULL DEFAULT 0,
            reserved_at TIMESTAMPTZ,
            available_at TIMESTAMPTZ NOT NULL,
            created_at TIMESTAMPTZ NOT NULL
        )",
    )
    .statement()
    .await?;
    conn.query(
        "CREATE TABLE IF NOT EXISTS failed_jobs (
            id BIGSERIAL PRIMARY KEY,
            job_id VARCHAR(36) NOT NULL UNIQUE,
            connection TEXT NOT NULL,
            queue TEXT NOT NULL,
            payload TEXT NOT NULL,
            exception TEXT NOT NULL,
            failed_at TIMESTAMPTZ NOT NULL
        )",
    )
    .statement()
    .await?;
    Ok(())
}

async fn record_event(kind: &str) -> laravel::Result<()> {
    let conn = laravel::db::default_connection()?;
    conn.query(
        "CREATE TABLE IF NOT EXISTS trigger_events (
            kind TEXT PRIMARY KEY
        )",
    )
    .statement()
    .await?;
    conn.query("INSERT INTO trigger_events (kind) VALUES ($1) ON CONFLICT (kind) DO NOTHING")
        .bind(kind)
        .statement()
        .await?;
    Ok(())
}

pub async fn setup() -> laravel::Result<String> {
    ensure_tables().await?;
    let conn = laravel::db::default_connection()?;
    conn.query("DELETE FROM trigger_events WHERE kind LIKE 'queue:%'")
        .statement()
        .await?;
    conn.query("DELETE FROM jobs").statement().await?;
    HostTriggerJob {
        label: "auto".into(),
    }
    .dispatch()
    .on_connection("database")
    .await?;
    Ok("dispatched".into())
}

pub async fn status() -> laravel::Result<String> {
    ensure_tables().await?;
    let conn = laravel::db::default_connection()?;
    let events: Vec<String> = conn
        .table("trigger_events")
        .order_by("kind")
        .pluck("kind")
        .await?;
    Ok(events.join(","))
}
