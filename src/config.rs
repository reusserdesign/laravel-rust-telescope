//! Telescope's settings, after laravel/telescope's `config/telescope.php`.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use laravel::config::Env;
use laravel::http::Request;

use crate::entry::{Entry, EntryType};

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type Authorizer = Arc<dyn for<'a> Fn(&'a Request) -> BoxFuture<'a, bool> + Send + Sync>;
type Filter = Arc<dyn Fn(&Entry) -> bool + Send + Sync>;
type BatchFilter = Arc<dyn Fn(&[Entry]) -> bool + Send + Sync>;
type Tagger = Arc<dyn Fn(&Entry) -> Vec<String> + Send + Sync>;
type AfterStoring = Arc<dyn Fn(&[Entry], &str) + Send + Sync>;

/// Telescope's settings. The service provider reads them from the environment, with
/// laravel/telescope's defaults, and keeps them as a config section, so an application may change
/// them with [`Telescope::configure`](crate::Telescope::configure) or `with_config`:
///
/// ```no_run
/// use laravel_telescope::Telescope;
///
/// Telescope::new().configure(|config| {
///     config.watchers.query.slow = std::time::Duration::from_millis(50);
///     config.ignore_paths.push("health*".to_owned());
/// });
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct TelescopeConfig {
    /// The master switch: `TELESCOPE_ENABLED`, on unless set. Off, nothing is recorded, and the
    /// dashboard says Telescope is disabled.
    pub enabled: bool,
    /// The host the dashboard answers on, or empty for every host: `TELESCOPE_DOMAIN`. Requests
    /// to it aren't recorded.
    pub domain: String,
    /// Where the dashboard lives: `TELESCOPE_PATH`, `telescope` unless set.
    pub path: String,
    /// The database connection that stores the entries, or empty for the default one:
    /// `TELESCOPE_DB_CONNECTION`.
    pub connection: String,
    /// How many rows each insert and delete writes at most: 1000.
    pub chunk: u64,
    /// Whether the application runs in the local environment (`APP_ENV=local`), where anyone may
    /// open the dashboard and every entry is stored.
    pub local: bool,
    /// Skips registering the dashboard's routes, so the application registers them itself with
    /// [`routes`](crate::routes), such as inside a group with middleware of its own.
    pub ignore_routes: bool,
    /// When not empty, only requests whose path matches one of these patterns, such as `api/*`,
    /// are recorded.
    pub only_paths: Vec<String>,
    /// Request path patterns that are never recorded. The dashboard's paths and Horizon's are
    /// always ignored.
    pub ignore_paths: Vec<String>,
    /// Console commands whose work is never recorded.
    pub ignore_commands: Vec<String>,
    /// Each watcher's switch and options.
    pub watchers: Watchers,
    /// Request headers whose values are replaced by `********`: `authorization` and
    /// `php-auth-pw`, and outside the local environment `cookie`, `set-cookie`, `x-csrf-token`,
    /// and `x-xsrf-token` too.
    pub hidden_request_headers: Vec<String>,
    /// Request parameters whose values are replaced by `********`, as dotted paths such as
    /// `card.number`: `password` and `password_confirmation`, and outside the local environment
    /// `_token` too.
    pub hidden_request_parameters: Vec<String>,
    /// JSON response fields whose values are replaced by `********`.
    pub hidden_response_parameters: Vec<String>,
    /// Shows the dashboard in its dark theme, as `Telescope::night()` does.
    pub night: bool,
    pub(crate) authorize: Option<Authorizer>,
    pub(crate) filter: Option<Filter>,
    pub(crate) filter_batch: Option<BatchFilter>,
    pub(crate) tag: Option<Tagger>,
    pub(crate) after_storing: Option<AfterStoring>,
}

impl fmt::Debug for TelescopeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TelescopeConfig")
            .field("enabled", &self.enabled)
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("connection", &self.connection)
            .field("local", &self.local)
            .field("watchers", &self.watchers)
            .finish_non_exhaustive()
    }
}

impl TelescopeConfig {
    /// The settings `env` gives, with laravel/telescope's defaults. `local` is whether the
    /// application runs in the local environment.
    #[must_use]
    pub fn from_env(env: &Env, local: bool) -> Self {
        let text = |key: &str| env.get::<String>(key).unwrap_or_default();
        let on = |key: &str| parse_bool(&text(key)).unwrap_or(true);
        let mut headers = vec!["authorization".to_owned(), "php-auth-pw".to_owned()];
        let mut parameters = vec!["password".to_owned(), "password_confirmation".to_owned()];
        if !local {
            headers.extend(["cookie", "set-cookie", "x-csrf-token", "x-xsrf-token"].map(str::to_owned));
            parameters.push("_token".to_owned());
        }
        let path = match text("TELESCOPE_PATH").trim_matches('/') {
            "" => "telescope".to_owned(),
            path => path.to_owned(),
        };

        Self {
            enabled: on("TELESCOPE_ENABLED"),
            domain: text("TELESCOPE_DOMAIN"),
            path,
            connection: text("TELESCOPE_DB_CONNECTION"),
            chunk: 1000,
            local,
            ignore_routes: false,
            only_paths: Vec::new(),
            ignore_paths: ["livewire*", "nova-api*", "pulse*", "_boost*", ".well-known*"]
                .map(str::to_owned)
                .to_vec(),
            ignore_commands: Vec::new(),
            watchers: Watchers {
                batch: Watcher::new(on("TELESCOPE_BATCH_WATCHER")),
                cache: CacheWatcher {
                    enabled: on("TELESCOPE_CACHE_WATCHER"),
                    ignore: Vec::new(),
                },
                client_request: ClientRequestWatcher {
                    enabled: on("TELESCOPE_CLIENT_REQUEST_WATCHER"),
                    ignore_hosts: Vec::new(),
                },
                command: CommandWatcher {
                    enabled: on("TELESCOPE_COMMAND_WATCHER"),
                    ignore: Vec::new(),
                },
                dump: DumpWatcher {
                    enabled: on("TELESCOPE_DUMP_WATCHER"),
                    always: parse_bool(&text("TELESCOPE_DUMP_WATCHER_ALWAYS")).unwrap_or(false),
                },
                event: EventWatcher {
                    enabled: on("TELESCOPE_EVENT_WATCHER"),
                    ignore: Vec::new(),
                },
                exception: Watcher::new(on("TELESCOPE_EXCEPTION_WATCHER")),
                gate: GateWatcher {
                    enabled: on("TELESCOPE_GATE_WATCHER"),
                    ignore_abilities: Vec::new(),
                },
                job: Watcher::new(on("TELESCOPE_JOB_WATCHER")),
                log: LogWatcher {
                    enabled: on("TELESCOPE_LOG_WATCHER"),
                    level: tracing::Level::ERROR,
                },
                mail: Watcher::new(on("TELESCOPE_MAIL_WATCHER")),
                model: ModelWatcher {
                    enabled: on("TELESCOPE_MODEL_WATCHER"),
                    events: vec!["created".to_owned(), "updated".to_owned(), "deleted".to_owned()],
                },
                notification: Watcher::new(on("TELESCOPE_NOTIFICATION_WATCHER")),
                query: QueryWatcher {
                    enabled: on("TELESCOPE_QUERY_WATCHER"),
                    slow: Duration::from_millis(100),
                },
                redis: Watcher::new(on("TELESCOPE_REDIS_WATCHER")),
                request: RequestWatcher {
                    enabled: on("TELESCOPE_REQUEST_WATCHER"),
                    size_limit: text("TELESCOPE_RESPONSE_SIZE_LIMIT").trim().parse().unwrap_or(64),
                    ignore_http_methods: Vec::new(),
                    ignore_status_codes: Vec::new(),
                },
                schedule: Watcher::new(on("TELESCOPE_SCHEDULE_WATCHER")),
                view: Watcher::new(on("TELESCOPE_VIEW_WATCHER")),
            },
            hidden_request_headers: headers,
            hidden_request_parameters: parameters,
            hidden_response_parameters: Vec::new(),
            night: false,
            authorize: None,
            filter: None,
            filter_batch: None,
            tag: None,
            after_storing: None,
        }
    }

    /// Decides who may open the dashboard outside the local environment from their user of type
    /// `U`, as the `viewTelescope` gate does. Without it, only the local environment may.
    ///
    /// ```no_run
    /// # #[derive(Clone)] struct User { id: i64, email: String }
    /// # impl laravel::auth::Authenticatable for User {
    /// #     type Id = i64;
    /// #     fn auth_id(&self) -> i64 { self.id }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// laravel_telescope::Telescope::new().configure(|config| {
    ///     config.gate(|user: &User| user.email == "taylor@laravel.com");
    /// });
    /// ```
    pub fn gate<U, F>(&mut self, gate: F) -> &mut Self
    where
        U: laravel::auth::Authenticatable,
        F: Fn(&U) -> bool + Send + Sync + 'static,
    {
        let gate = Arc::new(gate);
        self.authorize = Some(Arc::new(move |request: &Request| {
            let gate = Arc::clone(&gate);
            Box::pin(async move { matches!(request.user::<U>().await, Ok(Some(user)) if gate(&user)) })
        }));
        self
    }

    /// Decides from the request who may open the dashboard outside the local environment, for
    /// checks that need more than the user.
    pub fn authorize<F>(&mut self, authorize: F) -> &mut Self
    where
        F: for<'a> Fn(&'a Request) -> BoxFuture<'a, bool> + Send + Sync + 'static,
    {
        self.authorize = Some(Arc::new(authorize));
        self
    }

    /// Decides which entries are stored, as `Telescope::filter()` does. Without it, every entry
    /// is stored in the local environment and, elsewhere, only reported exceptions, failed
    /// requests and jobs, scheduled tasks, and entries with a monitored tag, as the
    /// `TelescopeServiceProvider` stub does.
    pub fn filter(&mut self, filter: impl Fn(&Entry) -> bool + Send + Sync + 'static) -> &mut Self {
        self.filter = Some(Arc::new(filter));
        self
    }

    /// Decides whether a whole batch, such as every entry of a request, is stored, as
    /// `Telescope::filterBatch()` does.
    pub fn filter_batch(&mut self, filter: impl Fn(&[Entry]) -> bool + Send + Sync + 'static) -> &mut Self {
        self.filter_batch = Some(Arc::new(filter));
        self
    }

    /// Adds tags to each entry, as `Telescope::tag()` does.
    pub fn tag(&mut self, tag: impl Fn(&Entry) -> Vec<String> + Send + Sync + 'static) -> &mut Self {
        self.tag = Some(Arc::new(tag));
        self
    }

    /// Runs after each batch is stored, with its entries and batch ID, as
    /// `Telescope::afterStoring()` does.
    pub fn after_storing(&mut self, hook: impl Fn(&[Entry], &str) + Send + Sync + 'static) -> &mut Self {
        self.after_storing = Some(Arc::new(hook));
        self
    }

    /// Hides more request headers, as `Telescope::hideRequestHeaders()` does.
    pub fn hide_request_headers<I: IntoIterator<Item = S>, S: Into<String>>(&mut self, headers: I) -> &mut Self {
        self.hidden_request_headers.extend(headers.into_iter().map(Into::into));
        self
    }

    /// Hides more request parameters, as `Telescope::hideRequestParameters()` does.
    pub fn hide_request_parameters<I: IntoIterator<Item = S>, S: Into<String>>(&mut self, parameters: I) -> &mut Self {
        self.hidden_request_parameters
            .extend(parameters.into_iter().map(Into::into));
        self
    }

    /// Hides JSON response fields, as `Telescope::hideResponseParameters()` does.
    pub fn hide_response_parameters<I: IntoIterator<Item = S>, S: Into<String>>(&mut self, parameters: I) -> &mut Self {
        self.hidden_response_parameters
            .extend(parameters.into_iter().map(Into::into));
        self
    }
}

/// Telescope's watchers. Each watcher's `TELESCOPE_*_WATCHER` variable turns it on or off, and
/// every watcher is on unless set.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Watchers {
    /// Queued job batches: Laravel for Rust dispatches nothing to watch, so it records nothing.
    pub batch: Watcher,
    pub cache: CacheWatcher,
    pub client_request: ClientRequestWatcher,
    pub command: CommandWatcher,
    pub dump: DumpWatcher,
    pub event: EventWatcher,
    pub exception: Watcher,
    pub gate: GateWatcher,
    pub job: Watcher,
    pub log: LogWatcher,
    pub mail: Watcher,
    pub model: ModelWatcher,
    pub notification: Watcher,
    pub query: QueryWatcher,
    pub redis: Watcher,
    pub request: RequestWatcher,
    pub schedule: Watcher,
    pub view: Watcher,
}

impl Watchers {
    /// Whether the watcher of entries of `entry_type` is on.
    #[must_use]
    pub const fn enabled(&self, entry_type: EntryType) -> bool {
        match entry_type {
            EntryType::Batch => false,
            EntryType::Cache => self.cache.enabled,
            EntryType::ClientRequest => self.client_request.enabled,
            EntryType::Command => self.command.enabled,
            EntryType::Dump => self.dump.enabled,
            EntryType::Event => self.event.enabled,
            EntryType::Exception => self.exception.enabled,
            EntryType::Gate => self.gate.enabled,
            EntryType::Job => self.job.enabled,
            EntryType::Log => self.log.enabled,
            EntryType::Mail => self.mail.enabled,
            EntryType::Model => self.model.enabled,
            EntryType::Notification => self.notification.enabled,
            EntryType::Query => self.query.enabled,
            EntryType::Redis => self.redis.enabled,
            EntryType::Request => self.request.enabled,
            EntryType::ScheduledTask => self.schedule.enabled,
            EntryType::View => self.view.enabled,
        }
    }
}

/// A watcher without options.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Watcher {
    pub enabled: bool,
}

impl Watcher {
    const fn new(enabled: bool) -> Self {
        Self { enabled }
    }
}

/// Records cache hits, misses, writes, and removals.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CacheWatcher {
    pub enabled: bool,
    /// Key patterns that aren't recorded.
    pub ignore: Vec<String>,
}

/// Records the application's outgoing HTTP requests.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ClientRequestWatcher {
    pub enabled: bool,
    /// Hosts whose requests aren't recorded.
    pub ignore_hosts: Vec<String>,
}

/// Records console commands.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CommandWatcher {
    pub enabled: bool,
    /// Commands that aren't recorded.
    pub ignore: Vec<String>,
}

/// Records [`dump`](crate::dump) calls.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct DumpWatcher {
    pub enabled: bool,
    /// Records dumps even when the dashboard's dumps screen isn't open:
    /// `TELESCOPE_DUMP_WATCHER_ALWAYS`, off unless set.
    pub always: bool,
}

/// Records the events of the types [`Telescope::watch_event`](crate::Telescope::watch_event)
/// names.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct EventWatcher {
    pub enabled: bool,
    /// Event type patterns, such as `app::events::Order*`, that aren't recorded.
    pub ignore: Vec<String>,
}

/// Records [`record_gate`](crate::record_gate) checks.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GateWatcher {
    pub enabled: bool,
    /// Abilities that aren't recorded.
    pub ignore_abilities: Vec<String>,
}

/// Records log lines.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct LogWatcher {
    pub enabled: bool,
    /// The lowest level recorded: `error`.
    pub level: tracing::Level,
}

/// Records the changes of the models
/// [`Telescope::watch_model`](crate::Telescope::watch_model) names.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ModelWatcher {
    pub enabled: bool,
    /// The model events recorded: `created`, `updated`, and `deleted`.
    pub events: Vec<String>,
}

/// Records database queries.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct QueryWatcher {
    pub enabled: bool,
    /// How long a query runs before it's tagged `slow`: 100 milliseconds.
    pub slow: Duration,
}

/// Records incoming HTTP requests.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RequestWatcher {
    pub enabled: bool,
    /// The largest response body kept, in kilobytes: `TELESCOPE_RESPONSE_SIZE_LIMIT`, 64 unless
    /// set.
    pub size_limit: u64,
    /// Methods whose requests aren't recorded.
    pub ignore_http_methods: Vec<String>,
    /// Response statuses that aren't recorded.
    pub ignore_status_codes: Vec<u16>,
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" | "(true)" => Some(true),
        "false" | "0" | "off" | "no" | "(false)" => Some(false),
        _ => None,
    }
}

/// Whether `value` matches `pattern`, in which `*` stands for any run of characters, as Laravel's
/// `Str::is` does.
pub(crate) fn matches(pattern: &str, value: &str) -> bool {
    if pattern == value {
        return true;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return false;
    }
    let Some(mut rest) = value.strip_prefix(parts[0]) else {
        return false;
    };
    let last = parts[parts.len() - 1];
    for part in &parts[1..parts.len() - 1] {
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// Whether `value` matches any of `patterns`.
pub(crate) fn matches_any<S: AsRef<str>>(patterns: &[S], value: &str) -> bool {
    patterns.iter().any(|pattern| matches(pattern.as_ref(), value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vars: &[(&str, &str)]) -> Env {
        vars.iter().copied().collect()
    }

    #[test]
    fn the_defaults_are_laravel_telescopes() {
        let config = TelescopeConfig::from_env(&env(&[]), false);
        assert!(config.enabled);
        assert_eq!(config.path, "telescope");
        assert_eq!(config.watchers.request.size_limit, 64);
        assert_eq!(config.watchers.query.slow, Duration::from_millis(100));
        assert_eq!(config.watchers.log.level, tracing::Level::ERROR);
        assert!(config.hidden_request_headers.contains(&"cookie".to_owned()));
        assert!(config.hidden_request_parameters.contains(&"_token".to_owned()));
        assert!(!config.watchers.enabled(EntryType::Batch));
        assert!(config.watchers.enabled(EntryType::View));

        let local = TelescopeConfig::from_env(&env(&[]), true);
        assert!(!local.hidden_request_headers.contains(&"cookie".to_owned()));
    }

    #[test]
    fn the_environment_turns_watchers_off() {
        let config = TelescopeConfig::from_env(
            &env(&[
                ("TELESCOPE_ENABLED", "false"),
                ("TELESCOPE_PATH", "/debug/"),
                ("TELESCOPE_QUERY_WATCHER", "false"),
                ("TELESCOPE_RESPONSE_SIZE_LIMIT", "8"),
                ("TELESCOPE_DB_CONNECTION", "telescope"),
            ]),
            false,
        );
        assert!(!config.enabled);
        assert_eq!(config.path, "debug");
        assert!(!config.watchers.enabled(EntryType::Query));
        assert_eq!(config.watchers.request.size_limit, 8);
        assert_eq!(config.connection, "telescope");
    }

    #[test]
    fn patterns_match_as_str_is_does() {
        assert!(matches("api/*", "api/users"));
        assert!(matches("*", "anything"));
        assert!(matches("telescope*", "telescope"));
        assert!(matches("a*c*e", "abcde"));
        assert!(!matches("a*c*e", "abcd"));
        assert!(!matches("api/*", "web/api/users"));
        assert!(matches("exact", "exact"));
        assert!(!matches("aa*aa", "aaa"));
    }
}
