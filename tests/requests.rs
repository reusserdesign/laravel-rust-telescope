mod support;

use laravel::http::{Json, Redirect};
use laravel::testing::prelude::*;
use laravel_telescope::{EntryQuery, EntryType, Telescope};
use support::{Value, configure, json, migrate, one, settle, stored, taylor, text};

async fn hello() -> &'static str {
    "Hello"
}

async fn orders() -> Json<Value> {
    Json(json!({ "orders": [1, 2], "secret": "s3cret" }))
}

async fn store_order(request: laravel::http::Request) -> Json<Value> {
    let _ = request;
    Json(json!({ "created": true }))
}

async fn working() -> laravel::Result<&'static str> {
    laravel::db::query!("select 1").scalar::<i64>().await?;
    laravel::cache::put("greeting", "hi", std::time::Duration::from_secs(60)).await?;
    let _: Option<String> = laravel::cache::get("greeting").await?;
    let _: Option<String> = laravel::cache::get("missing").await?;
    laravel::cache::forget("greeting").await?;
    tracing::error!(order = 42, "The payment gateway is slow");
    tracing::warn!("Below the log watcher's level");
    Ok("done")
}

async fn failing() -> laravel::Result<&'static str> {
    Err(laravel::Error::msg("the payment gateway timed out"))
}

async fn leaving() -> Redirect {
    Redirect::to("/elsewhere")
}

async fn health() -> &'static str {
    "ok"
}

async fn rendered() -> laravel::view::Html {
    tracing::debug!(target: "laravel::view", view = "orders.index", duration_ms = 1.5, "View rendered");
    tracing::debug!(
        target: "laravel::redis",
        connection = "default",
        command = "GET",
        commands = 1,
        duration_ms = 0.25,
        "Redis command executed"
    );
    laravel::view::Html::raw("<html></html>")
}

fn routes(builder: laravel::foundation::ApplicationBuilder) -> laravel::foundation::ApplicationBuilder {
    builder.with_routing(|routing, _| {
        routing.web(|route| {
            route.get("/", hello);
            route.get("/work", working);
            route.post("/fail", failing);
            route.get("/leave", leaving);
            route.get("/health", health);
            route.get("/rendered", rendered);
        });
        routing.api(|route| {
            route.get("/orders", orders);
            route.post("/orders", store_order);
        });
    })
}

#[laravel::test]
async fn a_request_is_recorded_with_its_response() {
    let app = routes(configure(Telescope::new())).create();
    migrate(&app).await;

    app.get("/api/orders?page=2").await.assert_ok();

    let request = one(&app, EntryType::Request).await;
    assert_eq!(text(&request, "method"), "GET");
    assert_eq!(text(&request, "uri"), "/api/orders?page=2");
    assert_eq!(request.content["response_status"], 200);
    assert_eq!(
        request.content["response"],
        json!({ "orders": [1, 2], "secret": "s3cret" })
    );
    assert!(text(&request, "controller_action").ends_with("orders"), "{request:?}");
    assert!(request.content["duration"].is_u64());
    assert!(request.content["memory"].is_number());
    assert!(!text(&request, "hostname").is_empty());
    assert_eq!(request.entry_type, "request");
    assert_eq!(request.batch_id.len(), 36);
}

#[laravel::test]
async fn request_payloads_and_headers_hide_secrets() {
    let app = routes(configure(Telescope::new().configure(|config| {
        config.hide_response_parameters(["created"]);
    })))
    .create();
    migrate(&app).await;

    app.post("/api/orders")
        .header("authorization", "Bearer abc")
        .json(json!({ "item": "mug", "password": "hunter2", "card": { "number": "4242" } }))
        .await
        .assert_ok();

    let request = one(&app, EntryType::Request).await;
    assert_eq!(request.content["payload"]["item"], "mug");
    assert_eq!(request.content["payload"]["password"], "********");
    assert_eq!(request.content["headers"]["authorization"], "********");
    assert_eq!(request.content["response"], json!({ "created": "********" }));
}

#[laravel::test]
async fn the_work_of_a_request_joins_its_batch() {
    let app = routes(configure(Telescope::new())).create();
    migrate(&app).await;

    app.get("/work").await.assert_ok();

    let request = one(&app, EntryType::Request).await;
    let batch = stored(&app, EntryQuery::new().batch(request.batch_id.clone()).limit(0)).await;
    let types: Vec<&str> = batch.iter().map(|entry| entry.entry_type.as_str()).collect();
    assert!(types.contains(&"query"), "{types:?}");
    assert!(types.contains(&"log"), "{types:?}");
    assert_eq!(types.iter().filter(|kind| **kind == "cache").count(), 4, "{types:?}");

    let log = one(&app, EntryType::Log).await;
    assert_eq!(text(&log, "level"), "error");
    assert_eq!(text(&log, "message"), "The payment gateway is slow");
    assert_eq!(log.content["context"]["order"], 42);

    let caches = stored(&app, EntryQuery::new().of_type(EntryType::Cache)).await;
    let kinds: Vec<String> = caches.iter().rev().map(|entry| text(entry, "type")).collect();
    assert_eq!(kinds, ["set", "hit", "missed", "forget"]);
    assert_eq!(text(&caches[0], "key"), "greeting");
}

#[laravel::test]
async fn a_failed_request_and_its_exception_are_recorded() {
    let app = routes(configure(Telescope::new())).create();
    migrate(&app).await;

    app.post("/fail").await.assert_status(500);

    let request = one(&app, EntryType::Request).await;
    assert_eq!(request.content["response_status"], 500);
    let exception = one(&app, EntryType::Exception).await;
    assert_eq!(text(&exception, "message"), "the payment gateway timed out");
    assert_eq!(exception.batch_id, request.batch_id);
    assert_eq!(exception.content["occurrences"], 1);
    assert!(exception.family_hash.is_some());
}

#[laravel::test]
async fn redirects_views_and_redis_commands_are_recorded() {
    let app = routes(configure(Telescope::new())).create();
    migrate(&app).await;

    app.get("/leave").await.assert_redirect();
    let request = one(&app, EntryType::Request).await;
    assert_eq!(text(&request, "response"), "Redirected to /elsewhere");

    app.get("/rendered").await.assert_ok();
    let view = one(&app, EntryType::View).await;
    assert_eq!(text(&view, "name"), "orders.index");
    assert_eq!(text(&view, "path"), "resources/views/orders/index.html");
    let redis = one(&app, EntryType::Redis).await;
    assert_eq!(text(&redis, "command"), "GET");
    assert_eq!(text(&redis, "connection"), "default");
    assert_eq!(text(&redis, "time"), "0.25");
    let requests = stored(&app, EntryQuery::new().of_type(EntryType::Request)).await;
    assert_eq!(
        requests[0].content["response"],
        json!({ "view": "orders.index", "data": {} })
    );
}

#[laravel::test]
async fn ignored_paths_methods_and_the_dashboard_are_not_recorded() {
    let app = routes(configure(Telescope::new().configure(|config| {
        config.ignore_paths.push("health".to_owned());
        config.watchers.request.ignore_http_methods.push("post".to_owned());
    })))
    .create();
    migrate(&app).await;

    app.get("/health").await.assert_ok();
    app.post("/api/orders").json(json!({})).await.assert_ok();
    app.get("/telescope").await.assert_ok();
    app.post("/telescope/telescope-api/requests")
        .json(json!({}))
        .await
        .assert_ok();
    settle().await;

    assert!(stored(&app, EntryQuery::new()).await.is_empty());
}

#[laravel::test]
async fn only_paths_limits_what_is_recorded() {
    let app = routes(configure(Telescope::new().configure(|config| {
        config.only_paths.push("api/*".to_owned());
    })))
    .create();
    migrate(&app).await;

    app.get("/").await.assert_ok();
    app.get("/api/orders").await.assert_ok();

    let request = one(&app, EntryType::Request).await;
    assert_eq!(text(&request, "uri"), "/api/orders");
}

#[laravel::test]
async fn the_requests_user_is_shown_and_tagged() {
    let app = routes(configure(Telescope::new().users::<support::User>())).create();
    migrate(&app).await;
    let user = taylor(&app).await;

    app.get("/").acting_as(&user).await.assert_ok();

    let request = one(&app, EntryType::Request).await;
    assert_eq!(
        request.content["user"],
        json!({ "id": user.id.to_string(), "name": "Taylor", "email": "taylor@example.com" })
    );
    let tagged = stored(&app, EntryQuery::new().tag(format!("Auth:{}", user.id))).await;
    assert_eq!(tagged.len(), 1);
}

#[laravel::test]
async fn nothing_is_recorded_when_telescope_is_disabled() {
    let app = routes(configure(Telescope::new()))
        .with_env("TELESCOPE_ENABLED", "false")
        .create();
    migrate(&app).await;

    app.get("/").await.assert_ok();
    app.get("/telescope").await.assert_not_found();
    settle().await;

    assert!(stored(&app, EntryQuery::new()).await.is_empty());
}
