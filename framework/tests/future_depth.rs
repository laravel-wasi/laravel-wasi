//! Application code that awaits database work must compile well within rustc's default
//! recursion limit. Framework futures that embed deep driver types push every caller's future
//! towards it, and the overflow surfaces at random as "queries overflow the depth limit".
//! This crate halves the limit, so that regression fails here first.

#![recursion_limit = "64"]

use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::event::Event;
use laravel::prelude::*;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Valid, Validate};
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Serialize, db::FromRow)]
struct Project {
    id: i64,
    name: String,
}

#[derive(Event)]
struct ProjectCreated;

#[derive(Deserialize, Validate)]
#[validate(anyone)]
struct NewProject {
    #[validate(required, unique("projects", "name"))]
    name: String,
}

async fn store(Valid(form): Valid<NewProject>) -> laravel::Result<Json<Project>> {
    let name = form.name;
    let project = db::transaction(async |tx| {
        let project = db::query!(tx, "INSERT INTO projects (name) VALUES ({name}) RETURNING id, name")
            .insert_returning_as::<Project>()
            .await?
            .or_abort(500)?;
        db::after_commit(async || Ok(())).await?;
        ProjectCreated.dispatch().await?;
        Ok(project)
    })
    .await?;

    Ok(Json(project))
}

async fn first_project() -> laravel::Result<Json<Project>> {
    let polled = async {
        loop {
            if let Some(project) = db::query!("SELECT id, name FROM projects ORDER BY id")
                .select_as::<Project>()
                .await?
                .into_iter()
                .next()
            {
                return Ok::<_, laravel::Error>(project);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };

    Ok(Json(tokio::time::timeout(Duration::from_secs(5), polled).await??))
}

fn application() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.default = "primary".into();
            config.database.connections.insert("primary".into(), connection);
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.post("/projects", store);
                route.get("/projects/first", first_project);
            });
        })
        .create()
}

#[tokio::test]
async fn handlers_that_validate_query_and_commit_compile_and_run() -> laravel::Result<()> {
    let app = application();
    app.scope(async || {
        db::query!("CREATE TABLE projects (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE)")
            .statement()
            .await
    })
    .await?;

    app.post("/api/projects")
        .json(serde_json::json!({ "name": "Laravel" }))
        .await
        .assert_ok();
    app.post("/api/projects")
        .json(serde_json::json!({ "name": "Laravel" }))
        .await
        .assert_unprocessable();
    app.get("/api/projects/first")
        .await
        .assert_ok()
        .assert_json(serde_json::json!({ "id": 1, "name": "Laravel" }));

    Ok(())
}
