mod support;

use laravel::testing::prelude::*;
use laravel_telescope::{EntryQuery, EntryType, Telescope};
use support::{configure, migrate, one, settle, stored};

async fn hello() -> &'static str {
    "Hello"
}

async fn reporting() -> &'static str {
    laravel::report(laravel::Error::msg("the cache is cold"));
    "reported"
}

fn app() -> Application {
    configure(Telescope::new())
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", hello);
                route.get("/report", reporting);
            });
        })
        .create()
}

#[laravel::test]
async fn install_checks_the_tables_and_names_the_dashboard() {
    let app = app();

    // A test database other than SQLite is migrated before each test.
    if std::env::var("TELESCOPE_TEST_DATABASE_URL")
        .unwrap_or_default()
        .is_empty()
    {
        app.command("telescope:install")
            .await
            .assert_successful()
            .assert_error_output_contains("Run the migrations");
    }

    migrate(&app).await;
    app.command("telescope:install")
        .await
        .assert_successful()
        .assert_error_output_contains("Telescope scaffolding installed successfully.")
        .assert_error_output_contains("/telescope");
}

#[laravel::test]
async fn clear_deletes_every_entry_and_monitored_tag() {
    let app = app();
    migrate(&app).await;
    app.get("/").await.assert_ok();
    one(&app, EntryType::Request).await;
    app.post("/telescope/telescope-api/monitored-tags")
        .json(serde_json::json!({ "tag": "slow" }))
        .await
        .assert_no_content();

    app.command("telescope:clear")
        .await
        .assert_successful()
        .assert_error_output_contains("Telescope entries cleared!");

    assert!(stored(&app, EntryQuery::new()).await.is_empty());
    let tags = app.scope(async || laravel_telescope::monitoring().await).await.unwrap();
    assert!(tags.is_empty());
}

#[laravel::test]
async fn pause_and_resume_stop_and_start_recording() {
    let app = app();
    migrate(&app).await;

    app.command("telescope:pause")
        .await
        .assert_successful()
        .assert_error_output_contains("Telescope watchers paused successfully.");
    app.get("/").await.assert_ok();
    settle().await;
    assert!(stored(&app, EntryQuery::new()).await.is_empty());

    app.command("telescope:resume")
        .await
        .assert_successful()
        .assert_error_output_contains("Telescope watchers resumed successfully.");
    app.get("/").await.assert_ok();
    one(&app, EntryType::Request).await;
}

#[laravel::test]
async fn list_shows_the_latest_entries() {
    let app = app();
    migrate(&app).await;
    app.get("/report").await.assert_ok();
    one(&app, EntryType::Exception).await;

    app.command("telescope:list")
        .await
        .assert_successful()
        .assert_output_contains("exception")
        .assert_output_contains("the cache is cold")
        .assert_output_contains("GET /report 200")
        .assert_error_output_contains("Showing 2 entries - No more entries");

    app.command("telescope:list request --limit=1")
        .await
        .assert_successful()
        .assert_error_output_contains("Showing 1 entry - Use --before=");

    let json = app.command("telescope:list exception --json").await;
    json.assert_successful();
    let listed: serde_json::Value = serde_json::from_str(json.output().trim()).unwrap();
    assert_eq!(listed[0]["content"]["message"], "the cache is cold");

    app.command("telescope:list nope")
        .await
        .assert_failed()
        .assert_error_output_contains("Invalid entry type \"nope\"");
    app.command("telescope:list --tag=missing")
        .await
        .assert_successful()
        .assert_error_output_contains("No entries found.");
}
