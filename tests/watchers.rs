mod support;

use laravel::console::{Console, clap};
use laravel::foundation::ApplicationBuilder;
use laravel::http::client;
use laravel::queue::{Queueable, job};
use laravel::testing::prelude::*;
use laravel_telescope::{EntryQuery, EntryType, Telescope};
use serde::Serialize;
use support::{User, configure, json, migrate, one, settle, stored, taylor, text, wait_for};

#[derive(Debug, Serialize)]
pub struct OrderShipped {
    pub order: i64,
}

#[derive(Queueable)]
pub struct SendInvoice {
    pub invoice: i64,
}

#[job]
impl SendInvoice {
    async fn handle(self) -> laravel::Result<()> {
        laravel::db::query!("select 7").scalar::<i64>().await?;
        tracing::error!(invoice = self.invoice, "Sending the invoice failed once");
        Ok(())
    }
}

#[derive(Queueable)]
pub struct ChargeCard {}

#[job(tries = 1)]
impl ChargeCard {
    async fn handle(self) -> laravel::Result<()> {
        Err(laravel::Error::msg("the card was declined"))
    }
}

/// Ship orders.
#[derive(clap::Parser)]
#[command(name = "orders:ship")]
pub struct ShipOrders {
    order: Option<String>,
    #[arg(long)]
    force: bool,
}

#[laravel::console::command]
impl ShipOrders {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let _ = (self.order, self.force);
        laravel::db::query!("select 2").scalar::<i64>().await?;
        SendInvoice { invoice: 7 }.dispatch().await?;
        console.info("Shipped.");
        Ok(())
    }
}

/// Bill a card.
#[derive(clap::Parser)]
#[command(name = "orders:bill")]
pub struct BillOrders {}

#[laravel::console::command]
impl BillOrders {
    async fn handle(self) -> laravel::Result<()> {
        ChargeCard {}.dispatch().await?;
        Ok(())
    }
}

/// Fail.
#[derive(clap::Parser)]
#[command(name = "orders:fail")]
pub struct FailingCommand {}

#[laravel::console::command]
impl FailingCommand {
    async fn handle(self) -> laravel::Result<()> {
        Err(laravel::Error::msg("the ledger is locked"))
    }
}

struct Welcome;

impl laravel::mail::Mailable for Welcome {
    fn build(&self) -> laravel::Result<laravel::mail::Message> {
        Ok(laravel::mail::Message::new()
            .subject("Welcome aboard")
            .text("Hello Taylor"))
    }
}

struct InvoicePaid;

async fn everything() -> laravel::Result<&'static str> {
    laravel::event::dispatch(OrderShipped { order: 42 }).await?;
    laravel_telescope::record_gate("update-order", false, [42]);
    laravel_telescope::record_notification::<InvoicePaid>("app::models::User:1", "mail", false);
    laravel_telescope::dump(&vec!["a", "<b>"]);
    client::get("https://api.example.com/rates?currency=eur").await?;
    laravel::mail::to("taylor@example.com").send(Welcome).await?;
    Ok("done")
}

async fn reporting() -> &'static str {
    laravel::report(laravel::Error::msg("the cache is cold"));
    "reported"
}

fn app(telescope: Telescope) -> ApplicationBuilder {
    configure(telescope)
        .with_commands(|commands, _| {
            commands.add::<ShipOrders>().add::<BillOrders>().add::<FailingCommand>();
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/everything", everything);
                route.get("/report", reporting);
            });
        })
}

#[laravel::test]
async fn queries_are_recorded_with_their_location_and_tagged_slow() {
    let app = app(Telescope::new().configure(|config| {
        config.watchers.query.slow = std::time::Duration::from_nanos(1);
    }))
    .create();
    migrate(&app).await;

    app.scope(async || laravel::db::query!("select 1").scalar::<i64>().await)
        .await
        .unwrap();

    let query = one(&app, EntryType::Query).await;
    assert_eq!(text(&query, "sql"), "select 1");
    assert_eq!(text(&query, "connection"), "app");
    let url = std::env::var("TELESCOPE_TEST_DATABASE_URL").unwrap_or_default();
    let driver = url.split_once(':').map_or("sqlite", |(scheme, _)| scheme);
    assert_eq!(text(&query, "driver"), driver);
    assert_eq!(text(&query, "file"), "tests/watchers.rs");
    assert_eq!(query.content["slow"], true);
    assert_eq!(query.family_hash.as_deref(), Some(text(&query, "hash").as_str()));
    let slow = stored(&app, EntryQuery::new().tag("slow")).await;
    assert_eq!(slow.len(), 1);
}

#[laravel::test]
async fn exceptions_count_their_occurrences() {
    let app = app(Telescope::new()).create();
    migrate(&app).await;

    app.get("/report").await.assert_ok();
    app.get("/report").await.assert_ok();

    let exceptions = stored(&app, EntryQuery::new().of_type(EntryType::Exception)).await;
    assert_eq!(exceptions.len(), 1, "the index shows the latest occurrence only");
    let latest = &exceptions[0];
    assert_eq!(text(latest, "message"), "the cache is cold");
    assert_eq!(latest.content["occurrences"], 2);
    assert_eq!(text(latest, "file"), "tests/watchers.rs");
    assert!(
        latest.content["line_preview"]
            .as_object()
            .is_some_and(|lines| !lines.is_empty())
    );
    let family = stored(&app, EntryQuery::new().family(latest.family_hash.clone().unwrap())).await;
    assert_eq!(family.len(), 2);
}

#[laravel::test]
async fn events_gates_notifications_dumps_mail_and_outgoing_requests_are_recorded() {
    let app = app(Telescope::new()
        .watch_event::<OrderShipped>()
        .configure(|config| config.watchers.dump.always = true))
    .create();
    migrate(&app).await;
    let http = app.scope(async || client::fake().with("api.example.com/*", 201)).await;

    app.get("/everything").await.assert_ok();
    app.scope(async || http.assert_sent_count(1)).await;

    let event = one(&app, EntryType::Event).await;
    assert!(text(&event, "name").ends_with("OrderShipped"), "{event:?}");
    assert_eq!(event.content["payload"], json!({ "order": 42 }));

    let gate = one(&app, EntryType::Gate).await;
    assert_eq!(text(&gate, "ability"), "update-order");
    assert_eq!(text(&gate, "result"), "denied");
    assert_eq!(gate.content["arguments"], json!([42]));

    let notification = one(&app, EntryType::Notification).await;
    assert!(text(&notification, "notification").ends_with("InvoicePaid"));
    assert_eq!(text(&notification, "channel"), "mail");

    let dump = one(&app, EntryType::Dump).await;
    assert!(text(&dump, "dump").contains("&lt;b&gt;"), "{dump:?}");

    let outgoing = one(&app, EntryType::ClientRequest).await;
    assert_eq!(text(&outgoing, "method"), "GET");
    assert!(
        text(&outgoing, "uri").starts_with("https://api.example.com/rates"),
        "{outgoing:?}"
    );
    assert_eq!(outgoing.content["response_status"], 201);
    let by_host = stored(&app, EntryQuery::new().tag("api.example.com")).await;
    assert_eq!(by_host.len(), 1);

    let mail = one(&app, EntryType::Mail).await;
    assert_eq!(text(&mail, "subject"), "Welcome aboard");
    assert!(text(&mail, "mailable").ends_with("Welcome"), "{mail:?}");
    assert_eq!(mail.content["to"], json!({ "taylor@example.com": null }));
    assert!(text(&mail, "html").contains("Hello Taylor"));
    assert!(text(&mail, "raw").contains("Subject: Welcome aboard"));
    let to_taylor = stored(&app, EntryQuery::new().tag("taylor@example.com")).await;
    assert_eq!(to_taylor.len(), 1);
}

#[laravel::test]
async fn dumps_are_dropped_unless_the_dumps_screen_is_open() {
    let app = app(Telescope::new()).create();
    migrate(&app).await;

    app.scope(async || laravel_telescope::dump("unseen")).await;
    settle().await;
    assert!(
        stored(&app, EntryQuery::new().of_type(EntryType::Dump))
            .await
            .is_empty()
    );

    app.post("/telescope/telescope-api/dumps")
        .json(json!({}))
        .await
        .assert_ok();
    app.scope(async || laravel_telescope::dump("seen")).await;
    let dump = one(&app, EntryType::Dump).await;
    assert!(text(&dump, "dump").contains("seen"));
}

#[laravel::test]
async fn model_changes_are_recorded_for_watched_models() {
    let app = app(Telescope::new().watch_model::<User>()).create();
    migrate(&app).await;

    let user = taylor(&app).await;
    app.scope(async || {
        let mut user = user.clone();
        laravel::model::update!(user { name: "Taylor Otwell" }).await?;
        user.delete().await
    })
    .await
    .unwrap();

    let models = wait_for(&app, EntryType::Model, 3).await;
    let actions: Vec<String> = models.iter().rev().map(|entry| text(entry, "action")).collect();
    assert_eq!(actions, ["created", "updated", "deleted"]);
    let updated = &models[1];
    assert_eq!(
        text(updated, "model"),
        format!("{}:{}", std::any::type_name::<User>(), user.id)
    );
    assert_eq!(updated.content["changes"]["name"], "Taylor Otwell");
    let tagged = stored(&app, EntryQuery::new().tag(text(updated, "model"))).await;
    assert_eq!(tagged.len(), 3);
}

#[laravel::test]
async fn a_command_is_recorded_with_its_work() {
    let app = app(Telescope::new()).create();
    migrate(&app).await;

    app.command("orders:ship 42 --force").await.assert_successful();

    let command = one(&app, EntryType::Command).await;
    assert_eq!(text(&command, "command"), "orders:ship");
    assert_eq!(command.content["exit_code"], 0);
    let batch = stored(&app, EntryQuery::new().batch(command.batch_id.clone()).limit(0)).await;
    assert!(
        batch
            .iter()
            .any(|entry| entry.entry_type == "query" && text(entry, "sql") == "select 2")
    );
}

#[laravel::test]
async fn a_failing_command_records_its_exit_code_and_exception() {
    let app = app(Telescope::new()).create();
    migrate(&app).await;

    app.command("orders:fail").await.assert_failed();

    let command = one(&app, EntryType::Command).await;
    assert_eq!(command.content["exit_code"], 1);
    let exception = one(&app, EntryType::Exception).await;
    assert_eq!(text(&exception, "message"), "the ledger is locked");
}

#[laravel::test]
async fn ignored_commands_record_nothing() {
    let app = app(Telescope::new().configure(|config| config.ignore_commands.push("orders:ship".to_owned()))).create();
    migrate(&app).await;

    app.command("orders:ship").await.assert_successful();
    settle().await;

    assert!(stored(&app, EntryQuery::new()).await.is_empty());
}

#[laravel::test]
async fn jobs_are_recorded_with_the_batch_of_their_run() {
    let app = app(Telescope::new()).create();
    migrate(&app).await;

    app.command("orders:ship").await.assert_successful();
    app.command("queue:work memory --stop-when-empty")
        .await
        .assert_successful();

    let job = one(&app, EntryType::Job).await;
    assert!(text(&job, "name").ends_with("SendInvoice"), "{job:?}");
    assert_eq!(text(&job, "status"), "processed");
    assert_eq!(text(&job, "connection"), "memory");
    assert_eq!(text(&job, "queue"), "default");
    assert_eq!(job.content["tries"], 1);
    assert_eq!(text(&job, "updated_batch_id"), job.batch_id);
    let run = stored(&app, EntryQuery::new().batch(job.batch_id.clone()).limit(0)).await;
    assert!(
        run.iter()
            .any(|entry| entry.entry_type == "query" && text(entry, "sql") == "select 7")
    );
    assert!(run.iter().any(|entry| entry.entry_type == "log"));
    // The worker itself isn't a command entry.
    assert_eq!(wait_for(&app, EntryType::Command, 1).await.len(), 1);
}

#[laravel::test]
async fn a_failed_job_is_recorded_with_its_error() {
    let app = app(Telescope::new()).create();
    migrate(&app).await;

    app.command("orders:bill").await.assert_successful();
    app.command("queue:work memory --stop-when-empty").await;

    let job = one(&app, EntryType::Job).await;
    assert_eq!(text(&job, "status"), "failed");
    assert_eq!(job.content["exception"]["message"], "the card was declined");
    let failed = stored(&app, EntryQuery::new().tag("failed")).await;
    assert_eq!(failed.len(), 1);
}

#[laravel::test]
async fn scheduled_tasks_are_recorded() {
    let app = app(Telescope::new())
        .with_schedule(|schedule, _| {
            schedule
                .call(|| async {
                    tracing::error!("Pruning failed once");
                })
                .name("prune")
                .every_minute();
            schedule.command("orders:ship 7").every_five_minutes();
        })
        .create();
    migrate(&app).await;

    app.command("schedule:run").await;

    let tasks = wait_for(&app, EntryType::ScheduledTask, 1).await;
    let prune = tasks
        .iter()
        .find(|task| text(task, "description") == "prune" || text(task, "command") == "prune")
        .expect("the prune task");
    assert_eq!(text(prune, "expression"), "* * * * *");
    assert_eq!(text(prune, "timezone"), "UTC");
    let batch = stored(&app, EntryQuery::new().batch(prune.batch_id.clone()).limit(0)).await;
    assert!(batch.iter().any(|entry| entry.entry_type == "log"));
    // `schedule:run` itself isn't a command entry.
    assert!(
        stored(&app, EntryQuery::new().of_type(EntryType::Command))
            .await
            .iter()
            .all(|command| text(command, "command") != "schedule:run")
    );
}

#[laravel::test]
async fn watchers_that_are_off_record_nothing() {
    let app = app(Telescope::new().configure(|config| {
        config.watchers.query.enabled = false;
        config.watchers.exception.enabled = false;
    }))
    .create();
    migrate(&app).await;

    app.get("/report").await.assert_ok();
    app.scope(async || laravel::db::query!("select 1").scalar::<i64>().await)
        .await
        .unwrap();
    settle().await;

    assert!(
        stored(&app, EntryQuery::new().of_type(EntryType::Query))
            .await
            .is_empty()
    );
    assert!(
        stored(&app, EntryQuery::new().of_type(EntryType::Exception))
            .await
            .is_empty()
    );
    assert_eq!(
        stored(&app, EntryQuery::new().of_type(EntryType::Request)).await.len(),
        1
    );
}
