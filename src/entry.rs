//! Entries: what a watcher records, before it's stored.

use std::fmt;
use std::sync::OnceLock;

use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The kind of an entry, as laravel/telescope's `EntryType` names it. It is stored in
/// `telescope_entries.type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EntryType {
    /// A queued job batch. Laravel for Rust dispatches nothing to watch, so none are recorded.
    Batch,
    Cache,
    ClientRequest,
    Command,
    Dump,
    Event,
    Exception,
    Gate,
    Job,
    Log,
    Mail,
    Model,
    Notification,
    Query,
    Redis,
    Request,
    #[serde(rename = "schedule")]
    ScheduledTask,
    View,
}

impl EntryType {
    /// Every entry type.
    pub const ALL: [Self; 18] = [
        Self::Batch,
        Self::Cache,
        Self::ClientRequest,
        Self::Command,
        Self::Dump,
        Self::Event,
        Self::Exception,
        Self::Gate,
        Self::Job,
        Self::Log,
        Self::Mail,
        Self::Model,
        Self::Notification,
        Self::Query,
        Self::Redis,
        Self::Request,
        Self::ScheduledTask,
        Self::View,
    ];

    /// The type's name, as it's stored.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Batch => "batch",
            Self::Cache => "cache",
            Self::ClientRequest => "client_request",
            Self::Command => "command",
            Self::Dump => "dump",
            Self::Event => "event",
            Self::Exception => "exception",
            Self::Gate => "gate",
            Self::Job => "job",
            Self::Log => "log",
            Self::Mail => "mail",
            Self::Model => "model",
            Self::Notification => "notification",
            Self::Query => "query",
            Self::Redis => "redis",
            Self::Request => "request",
            Self::ScheduledTask => "schedule",
            Self::View => "view",
        }
    }

    /// The type a stored name names.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == name)
    }
}

impl fmt::Display for EntryType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One thing a watcher recorded, such as a request or a query, before it's stored. Filters and
/// taggers receive it, as they receive `IncomingEntry` in laravel/telescope.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Entry {
    /// Identifies the entry: an ordered UUID, so later entries sort after earlier ones.
    pub uuid: String,
    /// Groups the entries recorded during one request, command, job, or scheduled task. It's set
    /// when the batch is stored.
    pub batch_id: String,
    /// The entry's type.
    pub entry_type: EntryType,
    /// Groups entries of one kind, such as occurrences of the same exception or runs of the same
    /// query.
    pub family_hash: Option<String>,
    /// What the dashboard shows. Its keys are laravel/telescope's.
    pub content: Map<String, Value>,
    /// Searchable labels, such as `Auth:1` or `slow`.
    pub tags: Vec<String>,
    /// When the entry was recorded.
    pub recorded_at: Timestamp,
    /// Marks an exception entry for a reported error.
    pub(crate) reportable: bool,
    /// Set before the filters run, when one of the entry's tags is monitored.
    pub(crate) monitored: bool,
}

impl Entry {
    /// An entry of `entry_type` with `content`, recorded now.
    #[must_use]
    pub fn new(entry_type: EntryType, mut content: Map<String, Value>) -> Self {
        content.insert("hostname".to_owned(), Value::String(hostname().to_owned()));
        Self {
            uuid: laravel::str::uuid7().to_string(),
            batch_id: String::new(),
            entry_type,
            family_hash: None,
            content,
            tags: Vec::new(),
            recorded_at: now(),
            reportable: false,
            monitored: false,
        }
    }

    /// Adds tags to the entry, skipping those it has and empty ones.
    pub fn add_tags<I, S>(&mut self, tags: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for tag in tags {
            let tag = tag.into();
            if !tag.is_empty() && !self.tags.contains(&tag) {
                self.tags.push(tag);
            }
        }
        self
    }

    /// Sets the entry's family hash.
    pub fn with_family_hash(&mut self, hash: impl Into<String>) -> &mut Self {
        self.family_hash = Some(hash.into());
        self
    }

    /// Whether the entry is a request.
    #[must_use]
    pub fn is_request(&self) -> bool {
        self.entry_type == EntryType::Request
    }

    /// Whether the entry is a request that answered with a `5xx` status.
    #[must_use]
    pub fn is_failed_request(&self) -> bool {
        self.is_request()
            && self
                .content
                .get("response_status")
                .and_then(Value::as_u64)
                .is_some_and(|status| status >= 500)
    }

    /// Whether the entry is a query.
    #[must_use]
    pub fn is_query(&self) -> bool {
        self.entry_type == EntryType::Query
    }

    /// Whether the entry is a query that ran longer than the query watcher's `slow`.
    #[must_use]
    pub fn is_slow_query(&self) -> bool {
        self.is_query() && self.content.get("slow").and_then(Value::as_bool) == Some(true)
    }

    /// Whether the entry is a job that failed.
    #[must_use]
    pub fn is_failed_job(&self) -> bool {
        self.entry_type == EntryType::Job && self.content.get("status").and_then(Value::as_str) == Some("failed")
    }

    /// Whether the entry is an exception.
    #[must_use]
    pub fn is_exception(&self) -> bool {
        self.entry_type == EntryType::Exception
    }

    /// Whether the entry is an exception the application reported.
    #[must_use]
    pub fn is_reportable_exception(&self) -> bool {
        self.is_exception() && self.reportable
    }

    /// Whether the entry is a scheduled task.
    #[must_use]
    pub fn is_scheduled_task(&self) -> bool {
        self.entry_type == EntryType::ScheduledTask
    }

    /// Whether the entry is a log line.
    #[must_use]
    pub fn is_log(&self) -> bool {
        self.entry_type == EntryType::Log
    }

    /// Whether the entry is a dump.
    #[must_use]
    pub fn is_dump(&self) -> bool {
        self.entry_type == EntryType::Dump
    }

    /// Whether the entry is an outgoing HTTP request.
    #[must_use]
    pub fn is_client_request(&self) -> bool {
        self.entry_type == EntryType::ClientRequest
    }

    /// Whether the entry is a cache operation.
    #[must_use]
    pub fn is_cache(&self) -> bool {
        self.entry_type == EntryType::Cache
    }

    /// Whether the entry is an event.
    #[must_use]
    pub fn is_event(&self) -> bool {
        self.entry_type == EntryType::Event
    }

    /// Whether one of the entry's tags is monitored from the dashboard.
    #[must_use]
    pub const fn has_monitored_tag(&self) -> bool {
        self.monitored
    }
}

/// The application's time, which a test may have moved, or the clock's outside the application.
pub(crate) fn now() -> Timestamp {
    if laravel::context::Context::current().is_some() {
        laravel::now().timestamp()
    } else {
        Timestamp::now()
    }
}

/// The machine's hostname, which every entry records.
pub(crate) fn hostname() -> &'static str {
    static HOSTNAME: OnceLock<String> = OnceLock::new();
    HOSTNAME.get_or_init(|| {
        #[cfg(unix)]
        {
            let mut buffer = [0_u8; 256];
            // SAFETY: the buffer is writable for its whole length, which is the length given.
            if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } == 0 {
                let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
                return String::from_utf8_lossy(&buffer[..end]).into_owned();
            }
        }
        std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .unwrap_or_else(|_| "localhost".to_owned())
    })
}

/// An MD5 digest in hexadecimal, as PHP's `md5` returns it.
pub(crate) fn md5(text: &str) -> String {
    use md5::{Digest as _, Md5};
    let digest = Md5::digest(text.as_bytes());
    let mut hex = String::with_capacity(32);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Builds a JSON object from key and value pairs.
macro_rules! content {
    ($($key:literal => $value:expr),* $(,)?) => {{
        let mut map = ::serde_json::Map::new();
        $(map.insert($key.to_owned(), ::serde_json::json!($value));)*
        map
    }};
}
pub(crate) use content;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_have_laravel_telescopes_names() {
        assert_eq!(EntryType::ScheduledTask.as_str(), "schedule");
        assert_eq!(EntryType::ClientRequest.as_str(), "client_request");
        assert_eq!(EntryType::parse("schedule"), Some(EntryType::ScheduledTask));
        assert_eq!(EntryType::parse("nope"), None);
        assert_eq!(serde_json::to_value(EntryType::ScheduledTask).unwrap(), "schedule");
    }

    #[test]
    fn md5_is_hexadecimal() {
        assert_eq!(md5(""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5("abc"), "900150983cd24fb0d6963f7d28e17f72");
    }
}
