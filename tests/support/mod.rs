//! A host application for the tests: a `User` model, Telescope's provider, routes, commands, a
//! job, and helpers that read what Telescope stored.
#![allow(dead_code, reason = "each test file uses part of the helpers")]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel::auth::{Authenticatable, RememberToken};
use laravel::config::database::ConnectionConfig;
use laravel::config::queue::ConnectionConfig as QueueConnection;
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::model::{create, model};
use laravel::queue::{Driver, Reservation, ReservedJob};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_telescope::{EntryQuery, EntryType, StoredEntry, Telescope};

laravel::db::migrations!(fn migrations = "tests/fixtures/migrations");

#[allow(unused_imports, reason = "each test file uses part of the helpers")]
pub use serde_json::{Value, json};

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub email_verified_at: Option<Timestamp>,
    #[serde(skip)]
    pub password: Option<PasswordHash>,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// The database the tests run on: SQLite in memory, or the PostgreSQL or MySQL database
/// `TELESCOPE_TEST_DATABASE_URL` names, which each test borrows a numbered copy of.
fn database_url() -> Option<String> {
    std::env::var("TELESCOPE_TEST_DATABASE_URL")
        .ok()
        .filter(|url| !url.is_empty())
}

/// A test application with Telescope installed, recording everything as in the local
/// environment.
pub fn configure(telescope: Telescope) -> ApplicationBuilder {
    configure_with(telescope.configure(|config| config.local = true))
}

/// A test application with Telescope installed as given, outside the local environment. The
/// tests' own `migrate` isn't recorded.
pub fn configure_with(telescope: Telescope) -> ApplicationBuilder {
    laravel_telescope::testing::install();
    let telescope = telescope.configure(|config| config.ignore_commands.push("migrate".to_owned()));
    let url = database_url();
    let queue = MemoryQueue::default();
    let builder = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("LOG_LEVEL", "debug"),
            ("MAIL_MAILER", "log"),
            ("QUEUE_CONNECTION", "memory"),
        ])
        .with_config(move |config, _| {
            let mut connection = ConnectionConfig::new(url.as_deref().unwrap_or("sqlite::memory:"));
            connection.max_connections = 1;
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
            config.queue.add_connection("memory", QueueConnection::custom("memory"));
        })
        .with_services(move |app| {
            let queue = queue.clone();
            app.queue().extend("memory", move |_app, _definition| {
                let queue = queue.clone();
                async move { Ok(queue) }
            });
        });
    let builder = if database_url().is_some() {
        builder.refresh_database()
    } else {
        builder
    };
    builder
        .with_migrations(migrations())
        .with_auth(|auth, _| {
            auth.session::<laravel::model::Users<User>>();
        })
        .with_providers(move |providers| {
            providers.add(telescope);
        })
}

/// Migrates, so Telescope's tables exist.
pub async fn migrate(app: &Application) {
    app.command("migrate").await.assert_successful();
}

/// Creates Taylor.
pub async fn taylor(app: &Application) -> User {
    app.scope(async || {
        create!(User {
            name: "Taylor",
            email: "taylor@example.com",
            password: None::<PasswordHash>,
        })
        .await
    })
    .await
    .unwrap()
}

/// The stored entries `query` selects, read in the application.
pub async fn stored(app: &Application, query: EntryQuery) -> Vec<StoredEntry> {
    app.scope(async move || laravel_telescope::entries(&query).await)
        .await
        .unwrap()
}

/// The stored entries of `entry_type`, waiting up to five seconds for at least `count`, since
/// commands and work outside requests are stored in the background.
pub async fn wait_for(app: &Application, entry_type: EntryType, count: usize) -> Vec<StoredEntry> {
    let started = std::time::Instant::now();
    loop {
        let entries = stored(app, EntryQuery::new().of_type(entry_type).limit(0)).await;
        if entries.len() >= count || started.elapsed() > Duration::from_secs(5) {
            return entries;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The one stored entry of `entry_type`, waiting for it.
pub async fn one(app: &Application, entry_type: EntryType) -> StoredEntry {
    let entries = wait_for(app, entry_type, 1).await;
    assert_eq!(entries.len(), 1, "one {entry_type} entry: {entries:#?}");
    entries.into_iter().next().unwrap()
}

/// Gives background stores a moment, before checking that nothing was stored.
pub async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

/// A field of an entry's content, as text.
pub fn text(entry: &StoredEntry, key: &str) -> String {
    match entry.content.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// A queue that keeps its jobs in memory.
#[derive(Clone, Default)]
pub struct MemoryQueue {
    jobs: Arc<Mutex<VecDeque<(String, String, u32)>>>,
}

pub struct MemoryJob {
    queue: String,
    payload: String,
    attempts: u32,
    jobs: Arc<Mutex<VecDeque<(String, String, u32)>>>,
}

impl ReservedJob for MemoryJob {
    fn queue(&self) -> &str {
        &self.queue
    }

    fn payload(&self) -> &str {
        &self.payload
    }

    fn attempts(&self) -> u32 {
        self.attempts
    }

    async fn renew(&self) -> laravel::Result<Reservation> {
        Ok(Reservation::Held)
    }

    async fn delete(&self) -> laravel::Result<Reservation> {
        Ok(Reservation::Held)
    }

    async fn release(&self, _delay: Duration) -> laravel::Result<Reservation> {
        self.jobs
            .lock()
            .unwrap()
            .push_back((self.queue.clone(), self.payload.clone(), self.attempts));
        Ok(Reservation::Held)
    }
}

impl Driver for MemoryQueue {
    type Job = MemoryJob;

    async fn push(&self, queue: &str, payload: String, _delay: Duration) -> laravel::Result<()> {
        self.jobs.lock().unwrap().push_back((queue.to_owned(), payload, 0));
        Ok(())
    }

    async fn reserve(&self, queues: &[String]) -> laravel::Result<Option<MemoryJob>> {
        let mut jobs = self.jobs.lock().unwrap();
        let Some(index) = jobs.iter().position(|(queue, _, _)| queues.contains(queue)) else {
            return Ok(None);
        };
        let (queue, payload, attempts) = jobs.remove(index).unwrap();
        Ok(Some(MemoryJob {
            queue,
            payload,
            attempts: attempts + 1,
            jobs: Arc::clone(&self.jobs),
        }))
    }

    async fn clear(&self, _queue: &str) -> laravel::Result<u64> {
        let mut jobs = self.jobs.lock().unwrap();
        let count = jobs.len() as u64;
        jobs.clear();
        Ok(count)
    }
}
