//! Telescope's console commands, which take laravel/telescope's names.

use laravel::console::{Console, clap};
use serde_json::Value;

use crate::entry::EntryType;
use crate::recorder::{Core, own, paused, set_paused};
use crate::storage::{ENTRIES, EntryQuery, MONITORING, StoredEntry, TAGS};

fn core(console: &mut Console) -> Option<std::sync::Arc<Core>> {
    let core = Core::current();
    if core.is_none() {
        console.error("Telescope isn't installed: add its service provider.");
    }
    core
}

/// Install all of the Telescope resources.
///
/// laravel/telescope's publishes its service provider, configuration, and migrations. Telescope
/// for Laravel for Rust reads its settings from the environment and registers its migrations, so
/// this checks that the tables exist and says where the dashboard is.
#[derive(clap::Parser)]
#[command(name = "telescope:install")]
pub struct InstallCommand {}

#[laravel::console::command]
impl InstallCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let Some(core) = core(console) else {
            return Ok(1);
        };
        let connection = if core.config.connection.is_empty() {
            laravel::db::connection(&laravel::config().database.default)?
        } else {
            laravel::db::connection(&core.config.connection)?
        };
        for table in [ENTRIES, TAGS, MONITORING] {
            if !own(connection.schema().has_table(table)).await? {
                console.warn("Telescope's tables don't exist yet. Run the migrations to create them: laravel migrate");
                return Ok(0);
            }
        }
        console.success("Telescope scaffolding installed successfully.");
        let url = format!(
            "{}/{}",
            laravel::config().app.url.trim_end_matches('/'),
            core.config.path
        );
        console.note("Dashboard", url);
        if !core.config.local {
            console.info("Outside the local environment, only the users TelescopeConfig::gate allows may open it.");
        }
        Ok(0)
    }
}

/// Prune stale entries from the Telescope database.
///
/// Schedule it to keep the tables small: `schedule.command("telescope:prune --hours=48").daily()`.
#[derive(clap::Parser)]
#[command(name = "telescope:prune")]
pub struct PruneCommand {
    /// The number of hours to retain Telescope data.
    #[arg(long, default_value_t = 24)]
    hours: u64,
    /// Retain exception data.
    #[arg(long)]
    keep_exceptions: bool,
}

#[laravel::console::command]
impl PruneCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let Some(core) = core(console) else {
            return Ok(1);
        };
        let hours = i64::try_from(self.hours).unwrap_or(i64::MAX / 3600);
        let before = crate::entry::now()
            .checked_sub(laravel::time::SignedDuration::from_hours(hours))
            .unwrap_or(laravel::time::Timestamp::MIN);
        let pruned = own(core.repository().prune(before, self.keep_exceptions)).await?;
        console.info(format!("{pruned} entries pruned."));
        Ok(0)
    }
}

/// Delete all Telescope data from storage.
#[derive(clap::Parser)]
#[command(name = "telescope:clear")]
pub struct ClearCommand {}

#[laravel::console::command]
impl ClearCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let Some(core) = core(console) else {
            return Ok(1);
        };
        own(core.repository().clear()).await?;
        console.info("Telescope entries cleared!");
        Ok(0)
    }
}

/// Pause all Telescope watchers.
#[derive(clap::Parser)]
#[command(name = "telescope:pause")]
pub struct PauseCommand {}

#[laravel::console::command]
impl PauseCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if !paused().await {
            set_paused(true).await?;
        }
        console.info("Telescope watchers paused successfully.");
        Ok(0)
    }
}

/// Unpause all Telescope watchers.
#[derive(clap::Parser)]
#[command(name = "telescope:resume")]
pub struct ResumeCommand {}

#[laravel::console::command]
impl ResumeCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if paused().await {
            set_paused(false).await?;
        }
        console.info("Telescope watchers resumed successfully.");
        Ok(0)
    }
}

/// List Telescope entries.
#[derive(clap::Parser)]
#[command(name = "telescope:list")]
pub struct ListCommand {
    /// Entry type (omit or pass an invalid type to list the valid ones).
    #[arg(value_name = "type")]
    entry_type: Option<String>,
    /// Filter by tag.
    #[arg(long)]
    tag: Option<String>,
    /// Filter by batch ID.
    #[arg(long)]
    batch: Option<String>,
    /// Filter by family hash.
    #[arg(long)]
    family: Option<String>,
    /// Max entries to show.
    #[arg(long, default_value_t = 20)]
    limit: u64,
    /// Pagination cursor (sequence ID).
    #[arg(long)]
    before: Option<i64>,
    /// Output entries as JSON.
    #[arg(long)]
    json: bool,
}

#[laravel::console::command]
impl ListCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let Some(core) = core(console) else {
            return Ok(1);
        };
        let mut query = EntryQuery::new();
        if let Some(name) = &self.entry_type {
            let Some(entry_type) = EntryType::parse(name) else {
                let names: Vec<&str> = EntryType::ALL.iter().map(|kind| kind.as_str()).collect();
                console.error(format!(
                    "Invalid entry type \"{name}\": use one of {}",
                    names.join(", ")
                ));
                return Ok(1);
            };
            query = query.of_type(entry_type);
        }
        if self.limit < 1 {
            console.error("The --limit option must be a positive integer.");
            return Ok(1);
        }
        query.tag = self.tag;
        query.batch_id = self.batch;
        query.family_hash = self.family;
        query.before = self.before;
        query.limit = Some(self.limit);
        let entries = own(core.repository().get(&query)).await?;
        if self.json {
            console.line(serde_json::to_string_pretty(&entries).unwrap_or_default());
            return Ok(0);
        }
        if entries.is_empty() {
            console.warn("No entries found.");
            return Ok(0);
        }
        let rows: Vec<[String; 4]> = entries
            .iter()
            .map(|entry| {
                [
                    entry.id.chars().take(8).collect(),
                    entry.entry_type.clone(),
                    summary(entry),
                    entry.created_at.clone(),
                ]
            })
            .collect();
        console.table(["UUID", "Type", "Summary", "Created"], rows);
        let next = match entries.last().and_then(|entry| entry.sequence) {
            Some(sequence) if entries.len() as u64 >= self.limit => format!("Use --before={sequence} for next page"),
            _ => "No more entries".to_owned(),
        };
        let noun = if entries.len() == 1 { "entry" } else { "entries" };
        console.info(format!("Showing {} {noun} - {next}", entries.len()));
        Ok(0)
    }
}

/// Describes an entry in a line.
pub(crate) fn summary(entry: &StoredEntry) -> String {
    let text = |key: &str| match entry.content.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let line = match EntryType::parse(&entry.entry_type) {
        Some(EntryType::Request | EntryType::ClientRequest) => {
            format!("{} {} {}", text("method"), text("uri"), text("response_status"))
        }
        Some(EntryType::Query) => format!("{} ({}ms)", text("sql"), text("time")),
        Some(EntryType::Exception) => format!("{}: {}", text("class"), text("message")),
        Some(EntryType::Log) => format!("{}: {}", text("level"), text("message")),
        Some(EntryType::Command) => format!("{} (exit {})", text("command"), text("exit_code")),
        Some(EntryType::ScheduledTask) => format!("{} {}", text("command"), text("expression")),
        Some(EntryType::Job) => format!("{} {}", text("name"), text("status")),
        Some(EntryType::Cache) => format!("{} {}", text("type"), text("key")),
        Some(EntryType::Event | EntryType::View) => text("name"),
        Some(EntryType::Mail) => text("subject"),
        Some(EntryType::Model) => format!("{} {}", text("action"), text("model")),
        Some(EntryType::Redis) => format!("{} ({}ms)", text("command"), text("time")),
        Some(EntryType::Gate) => format!("{} {}", text("ability"), text("result")),
        Some(EntryType::Notification) => format!("{} {}", text("notification"), text("channel")),
        _ => String::new(),
    };
    let line = line.trim();
    if line.chars().count() > 60 {
        format!("{}...", line.chars().take(60).collect::<String>())
    } else {
        line.to_owned()
    }
}
