mod support;

use laravel::testing::prelude::*;
use laravel_telescope::{EntryQuery, EntryType, Telescope};
use support::{User, configure, configure_with, json, migrate, settle, stored, taylor, wait_for};

async fn hello() -> &'static str {
    "Hello"
}

async fn reporting() -> &'static str {
    laravel::report(laravel::Error::msg("the cache is cold"));
    "reported"
}

fn app(telescope: Telescope, local: bool) -> Application {
    let builder = if local {
        configure(telescope)
    } else {
        configure_with(telescope)
    };
    builder
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", hello);
                route.get("/report", reporting);
            });
        })
        .create()
}

#[laravel::test]
async fn the_local_environment_may_open_the_dashboard() {
    let app = app(Telescope::new(), true);
    migrate(&app).await;

    app.get("/telescope").await.assert_ok();
    app.post("/telescope/telescope-api/requests")
        .json(json!({}))
        .await
        .assert_ok();
}

#[laravel::test]
async fn elsewhere_nobody_may_without_a_gate() {
    let app = app(Telescope::new(), false);
    migrate(&app).await;

    app.get("/telescope").await.assert_forbidden();
    app.post("/telescope/telescope-api/requests")
        .json(json!({}))
        .await
        .assert_forbidden();
    app.delete("/telescope/telescope-api/entries").await.assert_forbidden();
}

#[laravel::test]
async fn the_gate_decides_from_the_user() {
    let app = app(
        Telescope::new().configure(|config| {
            config.gate(|user: &User| user.email == "taylor@example.com");
        }),
        false,
    );
    migrate(&app).await;
    let taylor = taylor(&app).await;
    let abigail = app
        .scope(async || {
            laravel::model::create!(User {
                name: "Abigail",
                email: "abigail@example.com",
                password: None::<laravel::hash::PasswordHash>,
            })
            .await
        })
        .await
        .unwrap();

    app.get("/telescope").await.assert_forbidden();
    app.get("/telescope").acting_as(&abigail).await.assert_forbidden();
    app.get("/telescope").acting_as(&taylor).await.assert_ok();
    app.post("/telescope/telescope-api/requests")
        .acting_as(&taylor)
        .json(json!({}))
        .await
        .assert_ok();
}

#[laravel::test]
async fn an_authorize_hook_decides_from_the_request() {
    let app = app(
        Telescope::new().configure(|config| {
            config.authorize(|request| {
                let allowed = request.header("x-debug") == Some("yes");
                Box::pin(async move { allowed })
            });
        }),
        false,
    );
    migrate(&app).await;

    app.get("/telescope").await.assert_forbidden();
    app.get("/telescope").header("x-debug", "yes").await.assert_ok();
}

#[laravel::test]
async fn elsewhere_only_what_the_default_filter_keeps_is_stored() {
    let app = app(Telescope::new(), false);
    migrate(&app).await;

    app.get("/").await.assert_ok();
    settle().await;
    assert!(stored(&app, EntryQuery::new()).await.is_empty());

    app.get("/report").await.assert_ok();
    let exceptions = wait_for(&app, EntryType::Exception, 1).await;
    assert_eq!(exceptions.len(), 1);
    // The request that reported it isn't a failed request, so it isn't kept.
    assert!(
        stored(&app, EntryQuery::new().of_type(EntryType::Request))
            .await
            .is_empty()
    );
}

#[laravel::test]
async fn elsewhere_entries_with_a_monitored_tag_are_stored() {
    let app = app(Telescope::new().users::<User>(), false);
    migrate(&app).await;
    let user = taylor(&app).await;
    app.scope(async || {
        laravel::db::table("telescope_monitoring")
            .insert(laravel::db::Values::new().set("tag", format!("Auth:{}", user.id)))
            .await
    })
    .await
    .unwrap();

    app.get("/").acting_as(&user).await.assert_ok();

    let requests = wait_for(&app, EntryType::Request, 1).await;
    assert_eq!(requests.len(), 1);
}
