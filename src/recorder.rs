//! Batches: what one request, command, job, or scheduled task recorded, which Telescope stores
//! together under one batch ID once that work ends, as laravel/telescope stores the entries of
//! each request when it terminates.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use serde_json::{Value, json};

use crate::config::TelescopeConfig;
use crate::entry::{Entry, EntryType};
use crate::storage::Repository;
use crate::users::Users;

/// The cache key that pauses recording, as in laravel/telescope.
pub(crate) const PAUSE_KEY: &str = "telescope:pause-recording";

/// The cache key the dashboard's dumps screen sets while it's open, as in laravel/telescope.
pub(crate) const DUMP_KEY: &str = "telescope:dump-watcher";

tokio::task_local! {
    static OWN: ();
}

/// Runs `future` as Telescope's own work, such as storing entries or serving the dashboard, which
/// isn't recorded.
pub(crate) fn own<F: Future>(future: F) -> impl Future<Output = F::Output> {
    OWN.scope((), future)
}

/// Whether the current code is Telescope's own work.
pub(crate) fn is_own() -> bool {
    OWN.try_with(|()| ()).is_ok()
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Telescope in one application: its settings and who its users are.
pub(crate) struct Core {
    pub(crate) config: TelescopeConfig,
    pub(crate) users: Option<Arc<dyn Users>>,
    /// Keeps a storage failure from being reported for every batch, such as before the
    /// migrations have run.
    reported: AtomicBool,
}

/// The config section that hands the layer and the listeners their application's [`Core`].
#[derive(Clone, Default)]
pub(crate) struct Handle(pub(crate) Arc<OnceLock<Arc<Core>>>);

impl Core {
    pub(crate) fn new(config: TelescopeConfig, users: Option<Arc<dyn Users>>) -> Self {
        Self {
            config,
            users,
            reported: AtomicBool::new(false),
        }
    }

    /// The Telescope of the application the current code runs in.
    pub(crate) fn current() -> Option<Arc<Self>> {
        laravel::context::Context::current()?;
        laravel::config().get::<Handle>()?.0.get().cloned()
    }

    pub(crate) fn repository(&self) -> Repository {
        Repository::new(&self.config.connection, self.config.chunk)
    }

    /// Reports a failure to store entries, the first time.
    fn report(&self, error: laravel::Error) {
        if !self.reported.swap(true, Ordering::Relaxed) {
            laravel::report(error);
        }
    }
}

/// What a batch's work is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Request,
    Command,
    Job,
    Schedule,
    /// Work outside any request, command, job, or task.
    Loose,
}

/// The user a batch's entries show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct User {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) email: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct BatchState {
    pub(crate) entries: Vec<Entry>,
    pub(crate) user: Option<User>,
    pub(crate) stored: bool,
    /// The batch's mail entries by message ID, which several spans and lines fill in.
    pub(crate) mails: HashMap<String, String>,
    /// The mailable that rendered each message, by message ID.
    pub(crate) mailables: HashMap<String, String>,
    /// The error each job of the batch failed with for good, by job ID.
    pub(crate) failed_jobs: HashMap<String, String>,
    /// A request's route handler, which the group middleware finds.
    pub(crate) route: Option<String>,
    /// A request's session data once its handler ran, which the group middleware reads.
    pub(crate) session: Option<serde_json::Map<String, Value>>,
}

/// What one request, command, job, or scheduled task recorded.
#[derive(Debug)]
pub(crate) struct Batch {
    pub(crate) source: Source,
    pub(crate) state: Mutex<BatchState>,
}

impl Batch {
    pub(crate) fn new(source: Source) -> Self {
        Self {
            source,
            state: Mutex::new(BatchState::default()),
        }
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, BatchState> {
        lock(&self.state)
    }

    pub(crate) fn add(&self, entry: Entry) {
        let mut state = self.state();
        if !state.stored {
            state.entries.push(entry);
        }
    }

    /// Takes the entries to store, once.
    fn take(&self) -> Option<(Vec<Entry>, Option<User>)> {
        let mut state = self.state();
        if state.stored {
            return None;
        }
        state.stored = true;
        state.mails.clear();
        Some((std::mem::take(&mut state.entries), state.user.take()))
    }

    /// Discards what the batch recorded, such as for an ignored command.
    pub(crate) fn discard(&self) {
        let mut state = self.state();
        state.stored = true;
        state.entries.clear();
    }
}

/// Records `entry` in the batch of the work the current code runs for, unless it's Telescope's
/// own work, Telescope is off, or the entry's watcher is. An entry recorded outside any request,
/// command, job, or task is stored at once.
pub(crate) fn record(entry: Entry) {
    if is_own() {
        return;
    }
    let Some(core) = Core::current() else {
        return;
    };
    if !core.config.enabled || !core.config.watchers.enabled(entry.entry_type) {
        return;
    }
    match crate::layer::current_batch() {
        Some(batch) => batch.add(entry),
        None => {
            let batch = Arc::new(Batch::new(Source::Loose));
            batch.add(entry);
            store_later(batch, None);
        }
    }
}

/// Stores `batch` in the background, for work that ends where nothing can wait, such as in the
/// `tracing` layer. Outside the application's context, it stores in `context`, the one the work
/// ran in.
pub(crate) fn store_later(batch: Arc<Batch>, context: Option<&laravel::context::Context>) {
    if let Some(core) = Core::current() {
        let _ = laravel::task::background(own(async move {
            store(&core, &batch).await;
            Ok(())
        }));
        return;
    }
    let (Some(context), Ok(runtime)) = (context, tokio::runtime::Handle::try_current()) else {
        return;
    };
    runtime.spawn(context.clone().scope(own(async move {
        if let Some(core) = Core::current() {
            store(&core, &batch).await;
        }
    })));
}

/// Stores the entries of `batch` that pass the filters under one batch ID, unless recording is
/// paused. A failure is reported once.
pub(crate) async fn store(core: &Core, batch: &Batch) {
    own(store_batch(core, batch)).await;
}

async fn store_batch(core: &Core, batch: &Batch) {
    let Some((entries, user)) = batch.take() else {
        return;
    };
    if entries.is_empty() || paused().await {
        return;
    }
    let repository = core.repository();
    let monitored = match repository.monitoring().await {
        Ok(tags) => tags,
        Err(error) => return core.report(error),
    };
    let dumps = core.config.watchers.dump.always || laravel::cache::has(DUMP_KEY).await.unwrap_or(false);
    let config = &core.config;

    let mut kept = Vec::with_capacity(entries.len());
    for mut entry in entries {
        if entry.is_dump() && !dumps {
            continue;
        }
        if let Some(user) = &user {
            entry.content.insert(
                "user".to_owned(),
                json!({ "id": user.id, "name": user.name, "email": user.email }),
            );
            entry.add_tags([format!("Auth:{}", user.id)]);
        }
        if let Some(tag) = &config.tag {
            let tags = tag(&entry);
            entry.add_tags(tags);
        }
        entry.monitored = entry.tags.iter().any(|tag| monitored.contains(tag));
        let keep = match &config.filter {
            Some(filter) => filter(&entry),
            None => default_filter(config.local, &entry),
        };
        if keep {
            kept.push(entry);
        }
    }
    if kept.is_empty() || config.filter_batch.as_ref().is_some_and(|filter| !filter(&kept)) {
        return;
    }

    let batch_id = laravel::str::uuid7().to_string();
    for entry in &mut kept {
        entry.batch_id.clone_from(&batch_id);
        if entry.entry_type == EntryType::Job {
            // The dashboard shows the entries of the job's run beside it.
            entry
                .content
                .insert("updated_batch_id".to_owned(), Value::String(batch_id.clone()));
        }
    }
    if let Err(error) = repository.store(&mut kept).await {
        return core.report(error);
    }
    if let Some(after) = &config.after_storing {
        after(&kept, &batch_id);
    }
}

/// Keeps every entry in the local environment, and elsewhere only those the
/// `TelescopeServiceProvider` stub keeps.
fn default_filter(local: bool, entry: &Entry) -> bool {
    local
        || entry.is_reportable_exception()
        || entry.is_failed_request()
        || entry.is_failed_job()
        || entry.is_scheduled_task()
        || entry.has_monitored_tag()
}

/// Whether recording is paused from the dashboard or with `telescope:pause`.
pub(crate) async fn paused() -> bool {
    own(laravel::cache::get::<bool>(PAUSE_KEY))
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

/// Pauses recording for 30 days at most, or resumes it.
pub(crate) async fn set_paused(pause: bool) -> laravel::Result<()> {
    own(async move {
        if pause {
            laravel::cache::put(PAUSE_KEY, true, std::time::Duration::from_secs(30 * 24 * 60 * 60)).await
        } else {
            laravel::cache::forget(PAUSE_KEY).await.map(drop)
        }
    })
    .await
}
