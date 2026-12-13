//! The `tracing` layer that follows the framework's spans and log lines.
//!
//! Each request, command, job, and scheduled task runs in a span of its own, which the layer gives
//! a [`Batch`]. What happens inside the span joins that batch: the layer turns the framework's
//! cache, Redis, view, mail, and outgoing request spans and lines into entries, records a
//! command when the console says it finished, and records every other line at or above the log
//! watcher's level.

use std::sync::Arc;
use std::time::Instant;

use serde_json::{Map, Value as Json, json};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record as SpanRecord};
use tracing::{Event, Subscriber};
use tracing_subscriber::Registry;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use crate::config::matches_any;
use crate::entry::{Entry, EntryType, content};
use crate::recorder::{Batch, Core, Source, is_own, record, store_later};

/// Commands whose work Telescope never records: workers and the scheduler, whose jobs and tasks
/// it records on their own, and the commands laravel/telescope leaves out.
pub(crate) const UNRECORDED_COMMANDS: [&str; 15] = [
    "migrate:rollback",
    "migrate:fresh",
    "migrate:reset",
    "migrate:install",
    "package:discover",
    "queue:listen",
    "queue:work",
    "horizon",
    "horizon:work",
    "horizon:supervisor",
    "schedule:run",
    "schedule:work",
    "schedule:finish",
    "telescope:list",
    "telescope:show",
];

/// The layer that records an application's work for Telescope.
///
/// The service provider adds it to the application's log layers, so an application doesn't add
/// it itself. Tests that don't run the application's logger install it with
/// [`testing::install`](crate::testing::install).
#[derive(Debug, Clone, Copy, Default)]
pub struct TelescopeLayer {
    _private: (),
}

impl TelescopeLayer {
    /// The layer.
    #[must_use]
    pub const fn new() -> Self {
        Self { _private: () }
    }
}

/// A field's value, as a span or line recorded it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Text(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl Value {
    fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Int(n) => n.to_string(),
            Self::Float(n) => n.to_string(),
            Self::Bool(b) => b.to_string(),
        }
    }

    fn number(&self) -> f64 {
        #[expect(clippy::cast_precision_loss, reason = "durations and counts are far below 2^53")]
        match self {
            Self::Int(n) => *n as f64,
            Self::Float(n) => *n,
            Self::Text(text) => text.parse().unwrap_or(0.0),
            Self::Bool(b) => f64::from(u8::from(*b)),
        }
    }

    fn json(&self) -> Json {
        match self {
            Self::Text(text) => Json::String(text.clone()),
            Self::Int(n) => (*n).into(),
            Self::Float(n) => (*n).into(),
            Self::Bool(b) => (*b).into(),
        }
    }
}

/// The fields a span or line recorded, in order.
#[derive(Debug, Clone, Default)]
pub(crate) struct Fields(Vec<(&'static str, Value)>);

impl Fields {
    fn get(&self, name: &str) -> Option<&Value> {
        self.0
            .iter()
            .rev()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value)
    }

    fn text(&self, name: &str) -> String {
        self.get(name).map(Value::text).unwrap_or_default()
    }

    fn number(&self, name: &str) -> f64 {
        self.get(name).map_or(0.0, Value::number)
    }

    fn set(&mut self, name: &'static str, value: Value) {
        match self.0.iter_mut().find(|(key, _)| *key == name) {
            Some((_, slot)) => *slot = value,
            None => self.0.push((name, value)),
        }
    }
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.set(field.name(), Value::Text(format!("{value:?}")));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.set(field.name(), Value::Text(value.to_owned()));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.set(field.name(), Value::Int(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.set(field.name(), Value::Int(i64::try_from(value).unwrap_or(i64::MAX)));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.set(field.name(), Value::Float(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.set(field.name(), Value::Bool(value));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.set(field.name(), Value::Text(value.to_string()));
    }
}

/// A root span's batch, and the context its work runs in.
#[derive(Clone)]
struct Root {
    batch: Arc<Batch>,
    command: String,
    context: Option<laravel::context::Context>,
}

/// A framework span whose work becomes an entry when it closes.
#[derive(Debug)]
struct Leaf {
    kind: LeafKind,
    fields: Fields,
    started: Instant,
    batch: Arc<Batch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeafKind {
    OutgoingRequest,
    MailSend,
}

/// The source of a root span, from its target and name.
fn root_source(target: &str, name: &str) -> Option<Source> {
    match (target, name) {
        ("laravel::request", "request") => Some(Source::Request),
        ("laravel::console", "command") => Some(Source::Command),
        ("laravel::queue", "job") => Some(Source::Job),
        ("laravel::schedule", "scheduled_task") => Some(Source::Schedule),
        _ => None,
    }
}

/// The root that the span `id` belongs to, nearest first.
fn root_of<S>(ctx: &Context<'_, S>, id: &Id) -> Option<Root>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    ctx.span(id)?
        .scope()
        .find_map(|span| span.extensions().get::<Root>().cloned())
}

/// The batch of the work the current code runs for.
pub(crate) fn current_batch() -> Option<Arc<Batch>> {
    tracing::dispatcher::get_default(|dispatch| {
        let registry = dispatch.downcast_ref::<Registry>()?;
        let id = dispatch.current_span().id()?.clone();
        registry
            .span(&id)?
            .scope()
            .find_map(|span| span.extensions().get::<Root>().map(|root| Arc::clone(&root.batch)))
    })
}

impl<S> Layer<S> for TelescopeLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let metadata = attrs.metadata();
        let target = metadata.target();
        if !target.starts_with("laravel::") {
            return;
        }
        let mut fields = Fields::default();
        attrs.record(&mut fields);

        if let Some(source) = root_source(target, metadata.name()) {
            let Some(span) = ctx.span(id) else {
                return;
            };
            let nested = span
                .scope()
                .skip(1)
                .any(|parent| parent.extensions().get::<Root>().is_some());
            // A job that runs inline, on the sync connection, belongs to the work that dispatched
            // it, and so does a command that another command calls.
            if nested && matches!(source, Source::Job | Source::Command) {
                return;
            }
            let command = fields.text("command");
            if source == Source::Command && UNRECORDED_COMMANDS.contains(&command.as_str()) {
                return;
            }
            span.extensions_mut().insert(Root {
                batch: Arc::new(Batch::new(source)),
                command,
                context: laravel::context::Context::current(),
            });
            return;
        }

        let kind = match (target, metadata.name(), fields.text("otel.name").as_str()) {
            ("laravel::http::client", "http_client", _) => LeafKind::OutgoingRequest,
            ("laravel::mail", "mail", "mail.send") => LeafKind::MailSend,
            ("laravel::mail", "mail", "mail.render") => {
                if let Some(root) = root_of(&ctx, id) {
                    root.batch
                        .state()
                        .mailables
                        .insert(fields.text("mail.message.id"), fields.text("mail.mailable"));
                }
                return;
            }
            _ => return,
        };
        let Some(root) = root_of(&ctx, id) else {
            return;
        };
        if kind == LeafKind::MailSend {
            crate::watchers::mail::sending(&root.batch, &fields_of_mail(&fields));
        }
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(Leaf {
                kind,
                fields,
                started: Instant::now(),
                batch: root.batch,
            });
        }
    }

    fn on_record(&self, id: &Id, values: &SpanRecord<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else {
            return;
        };
        if let Some(leaf) = span.extensions_mut().get_mut::<Leaf>() {
            values.record(&mut leaf.fields);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        if is_own() {
            return;
        }
        let metadata = event.metadata();
        let target = metadata.target();
        let framework = target == "laravel" || target.starts_with("laravel::");
        if !framework && *metadata.level() == tracing::Level::TRACE {
            return;
        }
        let Some(core) = Core::current() else {
            return;
        };
        let watchers = &core.config.watchers;
        let root = ctx.event_span(event).and_then(|span| root_of(&ctx, &span.id()));

        let mut fields = Fields::default();
        event.record(&mut fields);
        let message = fields.text("message");
        match target {
            "laravel::cache" => {
                if watchers.cache.enabled
                    && let Some(entry) = cache_entry(&core, &message, &fields)
                {
                    record_in(root.as_ref(), entry);
                }
                return;
            }
            "laravel::redis" => {
                if message == "Redis command executed" {
                    let mut entry = Entry::new(
                        EntryType::Redis,
                        content! {
                            "connection" => fields.text("connection"),
                            "command" => fields.text("command"),
                            "time" => format!("{:.2}", fields.number("duration_ms")),
                        },
                    );
                    entry.add_tags([fields.text("connection")]);
                    record_in(root.as_ref(), entry);
                }
                return;
            }
            "laravel::view" => {
                if message == "View rendered" {
                    let name = fields.text("view");
                    let entry = Entry::new(
                        EntryType::View,
                        content! {
                            "name" => name,
                            "path" => view_path(&name),
                            "data" => Json::Array(Vec::new()),
                            "composers" => Json::Array(Vec::new()),
                        },
                    );
                    record_in(root.as_ref(), entry);
                }
                return;
            }
            "laravel::mail" => {
                let id = fields.text("id");
                match message.as_str() {
                    "Mail logged" => {
                        if let Some(root) = &root {
                            crate::watchers::mail::logged(&root.batch, &id, &fields_of_mail(&fields));
                        }
                    }
                    "Mail logged HTML" => {
                        if let Some(root) = &root {
                            crate::watchers::mail::logged_html(&root.batch, &id, &fields.text("html"));
                        }
                    }
                    _ => {}
                }
                return;
            }
            "laravel::console" if message == "Command finished" => {
                if let Some(root) = root.filter(|root| root.batch.source == Source::Command) {
                    finish_command(&core, &root, &fields);
                }
                return;
            }
            // The error handler logs each reported error, which the exception watcher records.
            "laravel::errors"
            | "laravel::request"
            | "laravel::http::client"
            | "laravel::db"
            | "laravel::sms"
            | "laravel::opentelemetry"
            | "laravel::untraced" => return,
            "laravel::queue" if message == "Job processed" => return,
            _ => {}
        }

        if !watchers.log.enabled || *metadata.level() > watchers.log.level {
            return;
        }
        let context: Map<String, Json> = fields
            .0
            .iter()
            .filter(|(key, _)| *key != "message" && !key.starts_with("log."))
            .map(|(key, value)| ((*key).to_owned(), value.json()))
            .collect();
        let entry = Entry::new(
            EntryType::Log,
            content! {
                "level" => level_name(*metadata.level()),
                "message" => message,
                "context" => context,
            },
        );
        record_in(root.as_ref(), entry);
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else {
            return;
        };
        let mut extensions = span.extensions_mut();
        let leaf = extensions.remove::<Leaf>();
        let root = extensions.remove::<Root>();
        drop(extensions);
        drop(span);
        if let Some(leaf) = leaf {
            close_leaf(leaf);
        }
        // A request, job, or task stores its batch when it ends. What's left, such as a command's
        // batch, is stored once its span closes.
        if let Some(root) = root
            && !root.batch.state().stored
        {
            store_later(Arc::clone(&root.batch), root.context.as_ref());
        }
    }
}

/// Records `entry` in `root`'s batch, or as [`record`] does without one.
fn record_in(root: Option<&Root>, entry: Entry) {
    match root {
        Some(root) if !is_own() => {
            if let Some(core) = Core::current()
                && core.config.enabled
                && core.config.watchers.enabled(entry.entry_type)
            {
                root.batch.add(entry);
            }
        }
        Some(_) => {}
        None => record(entry),
    }
}

/// The mail fields a span or line recorded, as names the mail watcher reads.
fn fields_of_mail(fields: &Fields) -> crate::watchers::mail::MailFields {
    crate::watchers::mail::MailFields {
        id: fields.text("mail.message.id"),
        mailer: fields.text("mail.mailer"),
        from: fields.text("from"),
        to: fields.text("to"),
        cc: fields.text("cc"),
        bcc: fields.text("bcc"),
        subject: fields.text("subject"),
        text: fields.text("text"),
    }
}

/// The level's name, as Monolog names it.
fn level_name(level: tracing::Level) -> &'static str {
    match level {
        tracing::Level::ERROR => "error",
        tracing::Level::WARN => "warning",
        tracing::Level::INFO => "info",
        tracing::Level::DEBUG | tracing::Level::TRACE => "debug",
    }
}

/// The path of the view `name` from the application's base path, as the view watcher records it.
fn view_path(name: &str) -> String {
    format!("resources/views/{}.html", name.replace('.', "/"))
}

/// The cache keys laravel/telescope never records.
const IGNORED_CACHE_KEYS: [&str; 5] = [
    "illuminate:queue:restart",
    "framework/schedule*",
    "laravel:reverb:restart",
    "telescope:*",
    "laravel:*",
];

/// Records a cache operation from one of the cache's lines, as the cache watcher records the
/// cache's events.
fn cache_entry(core: &Core, message: &str, fields: &Fields) -> Option<Entry> {
    let kind = match message {
        "Cache hit" => "hit",
        "Cache missed" => "missed",
        "Cache key written" => "set",
        "Cache key forgotten" => "forget",
        _ => return None,
    };
    let key = fields.text("key");
    if key.is_empty() || matches_any(&IGNORED_CACHE_KEYS, &key) || matches_any(&core.config.watchers.cache.ignore, &key)
    {
        return None;
    }
    let mut content = content! { "type" => kind, "key" => key };
    if kind == "set" {
        content.insert("value".to_owned(), Json::Null);
        content.insert("expiration".to_owned(), json!(fields.number("ttl_seconds")));
    }
    if kind == "hit" {
        content.insert("value".to_owned(), Json::Null);
    }
    Some(Entry::new(EntryType::Cache, content))
}

/// Records the command that finished from the console's line, as the command watcher records
/// `CommandFinished`, and stores the command's batch.
fn finish_command(core: &Core, root: &Root, fields: &Fields) {
    let name = root.command.clone();
    if core.config.ignore_commands.contains(&name) {
        root.batch.discard();
        return;
    }
    let watcher = &core.config.watchers.command;
    if watcher.enabled && !matches_any(&watcher.ignore, &name) {
        #[expect(clippy::cast_possible_truncation, reason = "an exit code")]
        let exit_code = fields.number("exit_code") as i64;
        let (arguments, options) = command_line(&name, std::env::args().collect());
        record_in(
            Some(root),
            Entry::new(
                EntryType::Command,
                content! {
                    "command" => name,
                    "exit_code" => exit_code,
                    "arguments" => arguments,
                    "options" => options,
                },
            ),
        );
    }
    store_later(Arc::clone(&root.batch), root.context.as_ref());
}

/// The arguments and options given to the command `name` on `args`, the process's command line,
/// when it ran `name`.
pub(crate) fn command_line(name: &str, args: Vec<String>) -> (Map<String, Json>, Map<String, Json>) {
    let mut arguments = content! { "command" => name };
    let mut options = Map::new();
    let Some(at) = args.iter().position(|arg| arg == name) else {
        return (arguments, options);
    };
    let mut position = 0;
    for arg in &args[at + 1..] {
        if let Some(option) = arg.strip_prefix('-') {
            let option = option.strip_prefix('-').unwrap_or(option);
            match option.split_once('=') {
                Some((key, value)) => options.insert(key.to_owned(), json!(value)),
                None => options.insert(option.to_owned(), json!(true)),
            };
            continue;
        }
        arguments.insert(position.to_string(), json!(arg));
        position += 1;
    }
    (arguments, options)
}

/// The host of `url`, without its port.
fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    host.split(':').next().unwrap_or_default().to_owned()
}

/// Records the work of a framework span once it closes.
fn close_leaf(leaf: Leaf) {
    if is_own() {
        return;
    }
    match leaf.kind {
        LeafKind::OutgoingRequest => {
            let Some(core) = Core::current() else {
                return;
            };
            if !core.config.enabled || !core.config.watchers.client_request.enabled {
                return;
            }
            let url = match leaf.fields.text("url.full") {
                url if url.is_empty() => leaf.fields.text("url"),
                url => url,
            };
            let host = host_of(&url);
            if core.config.watchers.client_request.ignore_hosts.contains(&host) {
                return;
            }
            let status = leaf.fields.number("status");
            let mut content = content! {
                "method" => leaf.fields.text("method"),
                "uri" => url,
                "headers" => Map::new(),
                "payload" => Map::new(),
                "duration" => leaf.started.elapsed().as_millis(),
            };
            if status > 0.0 {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a status code")]
                content.insert("response_status".to_owned(), json!(status as u16));
                content.insert("response_headers".to_owned(), json!({}));
                content.insert("response".to_owned(), json!("HTML Response"));
            } else if leaf.fields.text("otel.status_code") == "error" {
                content.insert("error".to_owned(), json!("The request failed"));
            }
            let mut entry = Entry::new(EntryType::ClientRequest, content);
            entry.add_tags([host]);
            if !leaf.batch.state().stored {
                leaf.batch.add(entry);
            }
        }
        LeafKind::MailSend => {
            if leaf.fields.text("otel.status_code") == "error" {
                crate::watchers::mail::failed(&leaf.batch, &leaf.fields.text("mail.message.id"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_is_read_after_the_command() {
        let args = ["app", "orders:ship", "42", "--force", "--queue=high", "-v"]
            .map(str::to_owned)
            .to_vec();
        let (arguments, options) = command_line("orders:ship", args);
        assert_eq!(Json::Object(arguments), json!({ "command": "orders:ship", "0": "42" }));
        assert_eq!(
            Json::Object(options),
            json!({ "force": true, "queue": "high", "v": true })
        );

        let (arguments, options) = command_line("orders:ship", vec!["app".to_owned()]);
        assert_eq!(Json::Object(arguments), json!({ "command": "orders:ship" }));
        assert!(options.is_empty());
    }

    #[test]
    fn hosts_are_read_from_urls() {
        assert_eq!(
            host_of("https://user:pass@api.example.com:8443/rates?x=1"),
            "api.example.com"
        );
        assert_eq!(host_of("http://localhost/"), "localhost");
    }

    #[test]
    fn levels_take_monologs_names() {
        assert_eq!(level_name(tracing::Level::WARN), "warning");
        assert_eq!(level_name(tracing::Level::TRACE), "debug");
    }

    #[test]
    fn view_paths_follow_the_views_directory() {
        assert_eq!(view_path("users.index"), "resources/views/users/index.html");
    }
}
