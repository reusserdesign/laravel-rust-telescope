mod support;

use std::sync::{Arc, Mutex};

use laravel::testing::prelude::*;
use laravel_telescope::{EntryQuery, EntryType, Telescope};
use support::{configure, migrate, one, settle, stored, text, wait_for};

async fn hello() -> &'static str {
    tracing::error!("Something happened");
    "Hello"
}

async fn reporting() -> &'static str {
    laravel::report(laravel::Error::msg("the cache is cold"));
    "reported"
}

fn app(telescope: Telescope) -> Application {
    configure(telescope)
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", hello);
                route.get("/report", reporting);
            });
        })
        .create()
}

/// Telescope without the query watcher, so moving entries into the past isn't recorded.
fn without_queries(telescope: Telescope) -> Telescope {
    telescope.configure(|config| config.watchers.query.enabled = false)
}

/// Moves every stored entry `hours` into the past.
async fn age(app: &Application, hours: i64) {
    let entries = stored(app, EntryQuery::new().limit(0)).await;
    app.scope(async move || {
        for entry in entries {
            let at = laravel::now().timestamp() - laravel::time::SignedDuration::from_hours(hours);
            laravel::db::table("telescope_entries")
                .filter(laravel::db::col("uuid").eq(entry.id.parse::<laravel::str::Uuid>().unwrap()))
                .update(laravel::db::Values::new().set("created_at", at))
                .await?;
        }
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[laravel::test]
async fn entries_are_stored_with_their_tags_and_batch() {
    let app = app(Telescope::new().configure(|config| {
        config.tag(|entry| {
            if entry.is_log() {
                vec!["noisy".to_owned()]
            } else {
                Vec::new()
            }
        });
    }));
    migrate(&app).await;

    app.get("/").await.assert_ok();

    let log = one(&app, EntryType::Log).await;
    let request = one(&app, EntryType::Request).await;
    assert_eq!(log.batch_id, request.batch_id);
    let tagged = stored(&app, EntryQuery::new().tag("noisy")).await;
    assert_eq!(tagged.len(), 1);
    assert_eq!(tagged[0].id, log.id);
    let found = app
        .scope(async move || laravel_telescope::find(&log.id).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.tags, ["noisy"]);
    assert_eq!(found.sequence, None);
    assert_eq!(found.created_at.len(), 19);
    // A shorter ID finds the latest entry whose ID starts with it.
    let prefix: String = request.id.chars().take(8).collect();
    let by_prefix = app
        .scope(async move || laravel_telescope::find(&prefix).await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_prefix.id, request.id);
}

#[laravel::test]
async fn filters_decide_what_is_stored() {
    let app = app(Telescope::new().configure(|config| {
        config.filter(|entry| !entry.is_log());
    }));
    migrate(&app).await;

    app.get("/").await.assert_ok();

    assert_eq!(wait_for(&app, EntryType::Request, 1).await.len(), 1);
    assert!(stored(&app, EntryQuery::new().of_type(EntryType::Log)).await.is_empty());
}

#[laravel::test]
async fn a_batch_filter_drops_whole_batches() {
    let app = app(Telescope::new().configure(|config| {
        config.filter_batch(|entries| !entries.iter().any(laravel_telescope::Entry::is_log));
    }));
    migrate(&app).await;

    app.get("/").await.assert_ok();
    settle().await;

    assert!(stored(&app, EntryQuery::new()).await.is_empty());
}

#[laravel::test]
async fn after_storing_receives_each_batch() {
    let seen: Arc<Mutex<Vec<(usize, String)>>> = Arc::default();
    let hook = Arc::clone(&seen);
    let app = app(Telescope::new().configure(move |config| {
        let hook = Arc::clone(&hook);
        config.after_storing(move |entries, batch_id| {
            hook.lock().unwrap().push((entries.len(), batch_id.to_owned()));
        });
    }));
    migrate(&app).await;

    app.get("/").await.assert_ok();

    let request = one(&app, EntryType::Request).await;
    assert_eq!(seen.lock().unwrap().clone(), [(2, request.batch_id)]);
}

#[laravel::test]
async fn old_entries_are_pruned() {
    let app = app(without_queries(Telescope::new()));
    migrate(&app).await;
    app.get("/report").await.assert_ok();
    age(&app, 48).await;
    app.get("/").await.assert_ok();

    app.command("telescope:prune --hours=24")
        .await
        .assert_successful()
        .assert_error_output_contains("2 entries pruned.");

    let left = stored(&app, EntryQuery::new().limit(0)).await;
    let types: Vec<&str> = left.iter().map(|entry| entry.entry_type.as_str()).collect();
    assert_eq!(types, ["request", "log"]);
}

#[laravel::test]
async fn pruning_may_keep_exceptions() {
    let app = app(without_queries(Telescope::new()));
    migrate(&app).await;
    app.get("/report").await.assert_ok();
    age(&app, 48).await;

    app.command("telescope:prune --keep-exceptions")
        .await
        .assert_successful()
        .assert_error_output_contains("1 entries pruned.");

    let exception = one(&app, EntryType::Exception).await;
    assert_eq!(text(&exception, "message"), "the cache is cold");
    assert!(
        stored(&app, EntryQuery::new().of_type(EntryType::Request))
            .await
            .is_empty()
    );
}

#[laravel::test]
async fn pruning_deletes_in_chunks() {
    let app = app(without_queries(Telescope::new()).configure(|config| config.chunk = 1));
    migrate(&app).await;
    for _ in 0..3 {
        app.get("/").await.assert_ok();
    }
    age(&app, 30).await;

    app.command("telescope:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("6 entries pruned.");
    assert!(stored(&app, EntryQuery::new()).await.is_empty());
}
