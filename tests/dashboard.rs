mod support;

use laravel::testing::prelude::*;
use laravel_telescope::{EntryQuery, EntryType, Telescope};
use support::{configure, json, migrate, one, stored, taylor, text, wait_for};

async fn hello() -> &'static str {
    "Hello"
}

async fn reporting() -> &'static str {
    laravel::report(laravel::Error::msg("the cache is cold"));
    "reported"
}

struct Welcome;

impl laravel::mail::Mailable for Welcome {
    fn build(&self) -> laravel::Result<laravel::mail::Message> {
        Ok(laravel::mail::Message::new().subject("Welcome").html("<p>Hello</p>"))
    }
}

async fn mailing() -> laravel::Result<&'static str> {
    laravel::mail::to("taylor@example.com").send(Welcome).await?;
    Ok("sent")
}

fn app(telescope: Telescope) -> Application {
    configure(telescope)
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", hello);
                route.get("/report", reporting);
                route.get("/mail", mailing);
            });
        })
        .create()
}

#[laravel::test]
async fn the_dashboard_is_served_with_its_settings() {
    let app = app(Telescope::new().configure(|config| config.night = true));
    migrate(&app).await;

    let response = app.get("/telescope").await;
    response.assert_ok();
    let html = response.text();
    assert!(html.contains("window.Telescope = {"), "the dashboard's variables");
    assert!(html.contains(r#""path":"telescope""#));
    assert!(html.contains(r#""recording":true"#));
    assert!(html.contains(r#"<meta name="csrf-token" content=""#));
    assert!(html.contains("<div id=\"telescope\" v-cloak>"));
    assert_eq!(response.header("cache-control"), Some("no-store"));

    // The single-page application answers on every path under the dashboard.
    app.get("/telescope/requests/abc").await.assert_ok();
}

#[laravel::test]
async fn entries_are_listed_with_the_watchers_status() {
    let app = app(Telescope::new().configure(|config| config.watchers.cache.enabled = false));
    migrate(&app).await;
    app.get("/").await.assert_ok();
    app.get("/").await.assert_ok();

    let response = app.post("/telescope/telescope-api/requests").json(json!({})).await;
    response.assert_ok();
    let body = response.json();
    assert_eq!(body["status"], "enabled");
    let entries = body["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["type"], "request");
    assert!(entries[0]["sequence"].as_i64().unwrap() > entries[1]["sequence"].as_i64().unwrap());

    // Pages start before a sequence, and take a number of entries.
    let first = entries[0]["sequence"].as_i64().unwrap();
    let page = app
        .post(format!("/telescope/telescope-api/requests?before={first}&take=1"))
        .json(json!({}))
        .await
        .json();
    assert_eq!(page["entries"].as_array().unwrap().len(), 1);
    assert_eq!(page["entries"][0]["id"], entries[1]["id"]);

    let off = app.post("/telescope/telescope-api/cache").json(json!({})).await.json();
    assert_eq!(off["status"], "off");
    assert_eq!(off["entries"], json!([]));
    let batches = app
        .post("/telescope/telescope-api/batches")
        .json(json!({}))
        .await
        .json();
    assert_eq!(batches["status"], "off");
}

#[laravel::test]
async fn an_entry_is_shown_with_its_batch() {
    let app = app(Telescope::new().users::<support::User>());
    migrate(&app).await;
    let user = taylor(&app).await;
    app.get("/report").acting_as(&user).await.assert_ok();

    let request = one(&app, EntryType::Request).await;
    let response = app
        .get(format!("/telescope/telescope-api/requests/{}", request.id))
        .await;
    response.assert_ok();
    let body = response.json();
    assert_eq!(body["entry"]["id"], request.id);
    assert_eq!(body["entry"]["tags"], json!([format!("Auth:{}", user.id)]));
    assert!(
        body["entry"]["content"]["user"]["avatar"]
            .as_str()
            .unwrap()
            .starts_with("https://www.gravatar.com/avatar/")
    );
    let batch: Vec<&str> = body["batch"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["type"].as_str().unwrap())
        .collect();
    assert!(batch.contains(&"request") && batch.contains(&"exception"), "{batch:?}");

    // An entry is found only under its own type.
    app.get(format!("/telescope/telescope-api/queries/{}", request.id))
        .await
        .assert_not_found();
    app.get("/telescope/telescope-api/requests/01a2704c-c0e5-7ea7-b33c-04c90d88fd2f")
        .await
        .assert_not_found();
}

#[laravel::test]
async fn an_exception_is_resolved() {
    let app = app(Telescope::new());
    migrate(&app).await;
    app.get("/report").await.assert_ok();
    let exception = one(&app, EntryType::Exception).await;

    let response = app
        .put(format!("/telescope/telescope-api/exceptions/{}", exception.id))
        .json(json!({ "resolved_at": "now" }))
        .await;
    response.assert_ok();

    assert_eq!(
        response.json()["entry"]["content"]["resolved_at"]
            .as_str()
            .unwrap()
            .len(),
        19
    );
    let stored = laravel_telescope_find(&app, &exception.id).await;
    assert!(!text(&stored, "resolved_at").is_empty());
}

async fn laravel_telescope_find(app: &Application, id: &str) -> laravel_telescope::StoredEntry {
    let id = id.to_owned();
    app.scope(async move || laravel_telescope::find(&id).await)
        .await
        .unwrap()
        .unwrap()
}

#[laravel::test]
async fn an_email_is_previewed_and_downloaded() {
    let app = app(Telescope::new());
    migrate(&app).await;
    app.get("/mail").await.assert_ok();
    let mail = one(&app, EntryType::Mail).await;

    let preview = app
        .get(format!("/telescope/telescope-api/mail/{}/preview", mail.id))
        .await;
    preview.assert_ok();
    assert_eq!(preview.text(), "<p>Hello</p>");
    assert_eq!(
        preview.header("content-security-policy"),
        Some("sandbox allow-popups allow-popups-to-escape-sandbox")
    );

    let download = app
        .get(format!("/telescope/telescope-api/mail/{}/download", mail.id))
        .await;
    download.assert_ok();
    assert_eq!(download.header("content-type"), Some("message/rfc822"));
    assert!(download.text().contains("Subject: Welcome"));
    assert_eq!(
        download.header("content-disposition"),
        Some(format!("attachment; filename=\"mail-{}.eml\"", mail.id).as_str())
    );
}

#[laravel::test]
async fn tags_are_monitored() {
    let app = app(Telescope::new());
    migrate(&app).await;

    app.post("/telescope/telescope-api/monitored-tags")
        .json(json!({ "tag": "Auth:1" }))
        .await
        .assert_no_content();
    app.post("/telescope/telescope-api/monitored-tags")
        .json(json!({ "tag": "slow" }))
        .await
        .assert_no_content();
    let tags = app.get("/telescope/telescope-api/monitored-tags").await.json();
    assert_eq!(tags["tags"], json!(["Auth:1", "slow"]));

    app.post("/telescope/telescope-api/monitored-tags/delete")
        .json(json!({ "tag": "slow" }))
        .await
        .assert_no_content();
    let tags = app.get("/telescope/telescope-api/monitored-tags").await.json();
    assert_eq!(tags["tags"], json!(["Auth:1"]));
}

#[laravel::test]
async fn recording_is_paused_and_resumed() {
    let app = app(Telescope::new());
    migrate(&app).await;

    app.post("/telescope/telescope-api/toggle-recording")
        .await
        .assert_no_content();
    let status = app
        .post("/telescope/telescope-api/requests")
        .json(json!({}))
        .await
        .json();
    assert_eq!(status["status"], "paused");
    assert!(app.get("/telescope").await.text().contains(r#""recording":false"#));
    app.get("/").await.assert_ok();
    assert!(stored(&app, EntryQuery::new()).await.is_empty());

    app.post("/telescope/telescope-api/toggle-recording")
        .await
        .assert_no_content();
    app.get("/").await.assert_ok();
    assert_eq!(wait_for(&app, EntryType::Request, 1).await.len(), 1);
}

#[laravel::test]
async fn every_entry_is_cleared() {
    let app = app(Telescope::new());
    migrate(&app).await;
    app.get("/report").await.assert_ok();
    assert!(!stored(&app, EntryQuery::new()).await.is_empty());

    app.delete("/telescope/telescope-api/entries").await.assert_no_content();

    assert!(stored(&app, EntryQuery::new()).await.is_empty());
}

#[laravel::test]
async fn the_dashboard_says_when_telescope_is_disabled_by_its_path() {
    let app = configure(Telescope::new().configure(|config| config.path = "debug/telescope".to_owned()))
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", hello);
            });
        })
        .create();
    migrate(&app).await;

    app.get("/debug/telescope").await.assert_ok();
    app.get("/telescope").await.assert_not_found();
    let listed = app
        .post("/debug/telescope/telescope-api/requests")
        .json(json!({}))
        .await
        .json();
    assert_eq!(listed["status"], "enabled");
}
