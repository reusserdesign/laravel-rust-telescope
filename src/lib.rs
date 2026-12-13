//! A debug assistant for [Laravel for Rust](https://github.com/laravel/rust-framework), after
//! [Laravel Telescope](https://github.com/laravel/telescope). It records the requests coming into
//! an application, its console commands, scheduled tasks, queued jobs, exceptions, log lines,
//! database queries, model changes, events, emails, cache operations, Redis commands, rendered
//! views, and outgoing HTTP requests, groups what happened during each request, command, job, or
//! task into a batch, and shows all of it in Telescope's own dashboard at `/telescope`.
//!
//! Register the service provider in `src/app.rs`, then run the migrations:
//!
//! ```no_run
//! use laravel::Application;
//! use laravel_telescope::Telescope;
//!
//! Application::configure().with_providers(|providers| {
//!     providers.add(Telescope::new());
//! });
//! ```
//!
//! In the local environment anyone may open the dashboard and every entry is stored. Elsewhere,
//! only the users [`TelescopeConfig::gate`] allows may open it, and only exceptions, failed
//! requests and jobs, scheduled tasks, and entries with a monitored tag are stored.

mod api;
mod commands;
mod config;
mod dashboard;
mod entry;
mod layer;
mod recorder;
mod request;
mod routes;
mod storage;
pub mod testing;
mod users;
mod watchers;

use std::sync::Arc;

use laravel::config::Env;
use laravel::config::app::Environment;
use laravel::container::{Container, Registrar};
use laravel::event::Dispatcher;
use laravel::foundation::ServiceProvider;
use serde::Serialize;

pub use self::commands::{ClearCommand, InstallCommand, ListCommand, PauseCommand, PruneCommand, ResumeCommand};
pub use self::config::{
    CacheWatcher, ClientRequestWatcher, CommandWatcher, DumpWatcher, EventWatcher, GateWatcher, LogWatcher,
    ModelWatcher, QueryWatcher, RequestWatcher, TelescopeConfig, Watcher, Watchers,
};
pub use self::entry::{Entry, EntryType};
pub use self::layer::TelescopeLayer;
pub use self::routes::routes;
pub use self::storage::{EntryQuery, StoredEntry};
pub use self::watchers::{dump, record_gate, record_notification};
use crate::recorder::{Core, Handle, own};
use crate::users::{Users, UsersOf};

laravel::db::migrations!(fn migrations = "database/migrations");

/// The laravel/telescope release whose dashboard, tables, and API this package follows.
pub const TELESCOPE_VERSION: &str = "5.29.0";

type Configure = Arc<dyn Fn(&mut TelescopeConfig) + Send + Sync>;
type Watch = Arc<dyn Fn(&mut Dispatcher) + Send + Sync>;

/// The service provider. It reads the settings from the environment, registers the migrations
/// and the `telescope:*` commands, and, unless `TELESCOPE_ENABLED` is false, the log layer,
/// middleware, listeners, reporter, and query listener that record the application's work, and
/// the dashboard's routes.
///
/// ```no_run
/// use laravel_telescope::Telescope;
/// # #[derive(Clone, serde::Serialize)] struct User { id: i64, name: String, email: String }
/// # impl laravel::auth::Authenticatable for User {
/// #     type Id = i64;
/// #     fn auth_id(&self) -> i64 { self.id }
/// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
/// #     fn remember_token(&self) -> Option<&str> { None }
/// # }
///
/// let telescope = Telescope::new()
///     .users::<User>()
///     .configure(|config| {
///         config.gate(|user: &User| user.email == "taylor@laravel.com");
///     });
/// ```
#[derive(Clone, Default)]
pub struct Telescope {
    configure: Vec<Configure>,
    watch: Vec<Watch>,
    users: Option<Arc<dyn Users>>,
}

impl std::fmt::Debug for Telescope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Telescope")
            .field("configure", &self.configure.len())
            .field("watch", &self.watch.len())
            .field("users", &self.users.is_some())
            .finish()
    }
}

impl Telescope {
    /// The service provider, with the settings the environment gives.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Changes the settings read from the environment.
    #[must_use]
    pub fn configure(mut self, configure: impl Fn(&mut TelescopeConfig) + Send + Sync + 'static) -> Self {
        self.configure.push(Arc::new(configure));
        self
    }

    /// Shows who made each request, by the ID, name, and email of the authenticated user of type
    /// `U`, and tags the request's entries `Auth:<id>`. The user is the one the session or a
    /// request guard authenticates for the request's route.
    #[must_use]
    pub fn users<U>(mut self) -> Self
    where
        U: laravel::auth::Authenticatable + Serialize,
    {
        self.users = Some(Arc::new(UsersOf::<U>::new()));
        self
    }

    /// Records each event of type `E` the application dispatches. Laravel for Rust has no
    /// listener of every event, so the event watcher records the types named here.
    #[must_use]
    pub fn watch_event<E: Serialize + Send + Sync + 'static>(mut self) -> Self {
        self.watch.push(Arc::new(|events: &mut Dispatcher| {
            events.listen(watchers::event::<E>);
        }));
        self
    }

    /// Records each creation, update, and deletion of model `M`. Laravel for Rust's model events
    /// are dispatched per model type, so the model watcher records the models named here.
    #[must_use]
    pub fn watch_model<M: laravel::model::Model>(mut self) -> Self {
        self.watch.push(Arc::new(|events: &mut Dispatcher| {
            events
                .listen(watchers::models::created::<M>)
                .listen(watchers::models::updated::<M>)
                .listen(watchers::models::deleted::<M>);
        }));
        self
    }
}

impl ServiceProvider for Telescope {
    fn config(&self, config: &mut laravel::config::Config, env: &Env) {
        let local = matches!(config.app.env, Environment::Local);
        let mut settings = TelescopeConfig::from_env(env, local);
        for configure in &self.configure {
            configure(&mut settings);
        }
        config.set(settings);
        config.set(Handle::default());
    }

    fn register(&self, app: &mut Registrar) {
        let settings = app.config().section::<TelescopeConfig>().clone();
        let core = Arc::new(Core::new(settings.clone(), self.users.clone()));
        let _ = app.config().section::<Handle>().0.set(Arc::clone(&core));

        app.migrations().add(migrations());
        app.commands()
            .add::<InstallCommand>()
            .add::<PruneCommand>()
            .add::<ClearCommand>()
            .add::<PauseCommand>()
            .add::<ResumeCommand>()
            .add::<ListCommand>();
        if !settings.enabled {
            return;
        }

        if !settings.ignore_routes {
            let routes_settings = settings.clone();
            app.routing().web(move |route| routes(route, &routes_settings));
        }
        app.logging().layer(TelescopeLayer::new());
        let middleware = app.middleware();
        middleware.prepend(request::Requests {
            core: Arc::clone(&core),
        });
        middleware.web(|web| {
            web.append(request::Details {
                core: Arc::clone(&core),
            });
        });
        middleware.api(|api| {
            api.append(request::Details {
                core: Arc::clone(&core),
            });
        });
        let events = app.events();
        events
            .listen(watchers::job_processed)
            .listen(watchers::job_failed)
            .listen(watchers::task_finished)
            .listen(watchers::task_failed);
        for watch in &self.watch {
            watch(events);
        }
        app.errors().report_all(watchers::exceptions::report);
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        if app
            .config()
            .get::<TelescopeConfig>()
            .is_some_and(|config| config.enabled)
            && let Ok(manager) = app.resolve::<laravel::db::DatabaseManager>().await
        {
            manager.listen(watchers::query);
        }
        Ok(())
    }
}

/// The stored entries `query` selects, latest first, as the dashboard lists them.
///
/// # Errors
///
/// Fails when the entries can't be read, such as before the migrations have run.
pub async fn entries(query: &EntryQuery) -> laravel::Result<Vec<StoredEntry>> {
    let core = Core::current().ok_or_else(|| laravel::Error::msg("Telescope isn't installed"))?;
    own(core.repository().get(query)).await
}

/// The stored entry with `id`, with its tags.
///
/// # Errors
///
/// Fails when the entry can't be read, such as before the migrations have run.
pub async fn find(id: &str) -> laravel::Result<Option<StoredEntry>> {
    let core = Core::current().ok_or_else(|| laravel::Error::msg("Telescope isn't installed"))?;
    own(core.repository().find(id)).await
}

/// The tags monitored from the dashboard.
///
/// # Errors
///
/// Fails when the tags can't be read, such as before the migrations have run.
pub async fn monitoring() -> laravel::Result<Vec<String>> {
    let core = Core::current().ok_or_else(|| laravel::Error::msg("Telescope isn't installed"))?;
    own(core.repository().monitoring()).await
}
