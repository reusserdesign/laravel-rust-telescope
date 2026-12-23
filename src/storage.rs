//! Storage: Telescope's tables, which take laravel/telescope's names and columns, read and written
//! as laravel/telescope's `DatabaseEntriesRepository` does.

use laravel::db::{self, Builder, Values, col};
use laravel::str::Uuid;
use laravel::time::Timestamp;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::entry::{Entry, EntryType, md5};

pub(crate) const ENTRIES: &str = "telescope_entries";
pub(crate) const TAGS: &str = "telescope_entries_tags";
pub(crate) const MONITORING: &str = "telescope_monitoring";

/// An entry as it's stored, which the dashboard's API returns, as laravel/telescope's
/// `EntryResult` does.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct StoredEntry {
    /// The entry's UUID.
    pub id: String,
    /// The entry's position in the table, which pages of entries start before. Single entries
    /// leave it out.
    pub sequence: Option<i64>,
    /// The batch the entry was stored with.
    pub batch_id: String,
    /// The entry's type, such as `request`.
    #[serde(rename = "type")]
    pub entry_type: String,
    /// What the dashboard shows.
    pub content: Map<String, Value>,
    /// The entry's tags. Lists of entries leave them out.
    pub tags: Vec<String>,
    /// The entry's family, such as an exception's occurrences.
    pub family_hash: Option<String>,
    /// When the entry was recorded, as `Y-m-d H:i:s` in UTC.
    pub created_at: String,
}

/// Which stored entries to read, as laravel/telescope's `EntryQueryOptions` say.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct EntryQuery {
    /// Entries of one type, or of every type.
    pub entry_type: Option<EntryType>,
    /// The entries of one batch.
    pub batch_id: Option<String>,
    /// Entries with any of these comma-separated tags.
    pub tag: Option<String>,
    /// The entries of one family.
    pub family_hash: Option<String>,
    /// Entries stored before the entry with this sequence.
    pub before: Option<i64>,
    /// The entries with these UUIDs.
    pub uuids: Vec<String>,
    /// How many entries to read at most: 50 unless set. `Some(0)` reads every one.
    pub limit: Option<u64>,
}

impl EntryQuery {
    /// Every entry, latest first.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Only entries of `entry_type`.
    #[must_use]
    pub const fn of_type(mut self, entry_type: EntryType) -> Self {
        self.entry_type = Some(entry_type);
        self
    }

    /// Only the entries of the batch `batch_id`.
    #[must_use]
    pub fn batch(mut self, batch_id: impl Into<String>) -> Self {
        self.batch_id = Some(batch_id.into());
        self
    }

    /// Only entries with one of these comma-separated tags.
    #[must_use]
    pub fn tag(mut self, tag: impl Into<String>) -> Self {
        self.tag = Some(tag.into());
        self
    }

    /// Only the entries of the family `hash`.
    #[must_use]
    pub fn family(mut self, hash: impl Into<String>) -> Self {
        self.family_hash = Some(hash.into());
        self
    }

    /// Only entries stored before the entry with `sequence`.
    #[must_use]
    pub const fn before(mut self, sequence: i64) -> Self {
        self.before = Some(sequence);
        self
    }

    /// At most `limit` entries, or every one for `0`.
    #[must_use]
    pub const fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// A row of `telescope_entries`.
#[derive(Debug, db::FromRow)]
struct Row {
    sequence: i64,
    uuid: Uuid,
    batch_id: Uuid,
    family_hash: Option<String>,
    entry_type: String,
    content: String,
    created_at: Option<Timestamp>,
}

impl Row {
    fn result(self, tags: Vec<String>, with_sequence: bool) -> StoredEntry {
        let content = match serde_json::from_str(&self.content) {
            Ok(Value::Object(content)) => content,
            _ => Map::new(),
        };
        StoredEntry {
            id: self.uuid.to_string(),
            sequence: with_sequence.then_some(self.sequence),
            batch_id: self.batch_id.to_string(),
            entry_type: self.entry_type,
            content,
            tags,
            family_hash: self.family_hash,
            created_at: self
                .created_at
                .map(|at| at.strftime("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_default(),
        }
    }
}

/// Reads and writes the entries.
#[derive(Debug, Clone)]
pub(crate) struct Repository {
    connection: String,
    chunk: u64,
}

fn parse_uuid(id: &str) -> Uuid {
    id.parse().unwrap_or_default()
}

impl Repository {
    pub(crate) fn new(connection: &str, chunk: u64) -> Self {
        Self {
            connection: connection.to_owned(),
            chunk: chunk.max(1),
        }
    }

    fn table(&self, name: &str) -> Builder {
        let table = db::table(name);
        if self.connection.is_empty() {
            table
        } else {
            table.connection(self.connection.clone())
        }
    }

    fn chunk(&self) -> usize {
        usize::try_from(self.chunk).unwrap_or(usize::MAX)
    }

    /// Inserts entries and their tags. An exception hides its earlier occurrences from the index
    /// and counts them.
    pub(crate) async fn store(&self, entries: &mut [Entry]) -> laravel::Result<()> {
        for entry in entries.iter_mut().filter(|entry| entry.is_exception()) {
            self.prepare_exception(entry).await?;
        }
        let rows: Vec<Values> = entries
            .iter()
            .map(|entry| {
                Values::new()
                    .set("uuid", parse_uuid(&entry.uuid))
                    .set("batch_id", parse_uuid(&entry.batch_id))
                    .set("family_hash", entry.family_hash.clone())
                    .set("should_display_on_index", true)
                    .set("type", entry.entry_type.as_str())
                    .set(
                        "content",
                        serde_json::to_string(&entry.content).unwrap_or_else(|_| "{}".to_owned()),
                    )
                    .set("created_at", entry.recorded_at)
            })
            .collect();
        // Laravel runs a write once more when the connection drops during it, even if the
        // database already committed it. Entries have unique UUIDs, so ignoring the rows that
        // already exist keeps that retry from failing the batch and losing its tags.
        for chunk in rows.chunks(self.chunk()) {
            self.table(ENTRIES).insert_or_ignore(chunk.to_vec()).await?;
        }

        let tags: Vec<Values> = entries
            .iter()
            .flat_map(|entry| {
                entry.tags.iter().map(|tag| {
                    Values::new()
                        .set("entry_uuid", parse_uuid(&entry.uuid))
                        .set("tag", tag.clone())
                })
            })
            .collect();
        for chunk in tags.chunks(self.chunk()) {
            self.table(TAGS).insert_or_ignore(chunk.to_vec()).await?;
        }
        Ok(())
    }

    /// Counts the earlier occurrences of the exception `entry`, and hides them from the index, so
    /// it shows only the latest.
    async fn prepare_exception(&self, entry: &mut Entry) -> laravel::Result<()> {
        let hash = entry.family_hash.get_or_insert_with(|| md5(&entry.uuid)).clone();
        let family = col("type").eq(EntryType::Exception.as_str()) & col("family_hash").eq(hash.clone());
        let occurrences = self.table(ENTRIES).filter(family.clone()).count().await?;
        self.table(ENTRIES)
            .filter(family & col("should_display_on_index").eq(true))
            .update(Values::new().set("should_display_on_index", false))
            .await?;
        entry
            .content
            .insert("occurrences".to_owned(), Value::from(occurrences + 1));
        Ok(())
    }

    fn select(&self) -> Builder {
        self.table(ENTRIES).select((
            "sequence",
            "uuid",
            "batch_id",
            "family_hash",
            col("type").alias("entry_type"),
            "content",
            "created_at",
        ))
    }

    /// The entry with `id`, or the latest whose ID starts with `id` when it's a shorter
    /// hexadecimal prefix, with its tags.
    pub(crate) async fn find(&self, id: &str) -> laravel::Result<Option<StoredEntry>> {
        let id = id.trim().to_ascii_lowercase();
        let query = if let Ok(uuid) = id.parse::<Uuid>() {
            self.select().filter(col("uuid").eq(uuid))
        } else if !id.is_empty() && id.len() < 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            let candidates: Vec<Row> = self.select().order_by(col("sequence").desc()).limit(500).get().await?;
            let found = candidates.into_iter().find(|row| row.uuid.to_string().starts_with(&id));
            return match found {
                Some(row) => {
                    let tags = self.tags_of(row.uuid).await?;
                    Ok(Some(row.result(tags, false)))
                }
                None => Ok(None),
            };
        } else {
            return Ok(None);
        };
        let Some(row) = query.first::<Row>().await? else {
            return Ok(None);
        };
        let tags = self.tags_of(row.uuid).await?;
        Ok(Some(row.result(tags, false)))
    }

    async fn tags_of(&self, uuid: Uuid) -> laravel::Result<Vec<String>> {
        self.table(TAGS)
            .filter(col("entry_uuid").eq(uuid))
            .order_by("tag")
            .pluck::<String>("tag")
            .await
    }

    /// The entries `query` selects, latest first.
    pub(crate) async fn get(&self, query: &EntryQuery) -> laravel::Result<Vec<StoredEntry>> {
        let mut builder = self.select();
        if let Some(entry_type) = query.entry_type {
            builder = builder.filter(col("type").eq(entry_type.as_str()));
        }
        if let Some(batch_id) = query.batch_id.as_deref().filter(|id| !id.is_empty()) {
            builder = builder.filter(col("batch_id").eq(parse_uuid(batch_id)));
        }
        let tags: Vec<String> = query
            .tag
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect();
        if !tags.is_empty() {
            builder = builder.filter(
                col("uuid").is_in(
                    self.table(TAGS)
                        .select(("entry_uuid",))
                        .filter(col("tag").is_in(tags.clone())),
                ),
            );
        }
        if let Some(hash) = query.family_hash.as_deref().filter(|hash| !hash.is_empty()) {
            builder = builder.filter(col("family_hash").eq(hash.to_owned()));
        }
        if let Some(before) = query.before.filter(|before| *before > 0) {
            builder = builder.filter(col("sequence").lt(before));
        }
        if !query.uuids.is_empty() {
            builder =
                builder.filter(col("uuid").is_in(query.uuids.iter().map(|id| parse_uuid(id)).collect::<Vec<_>>()));
        }
        let unfiltered = query.family_hash.as_deref().is_none_or(str::is_empty)
            && tags.is_empty()
            && query.batch_id.as_deref().is_none_or(str::is_empty);
        if unfiltered {
            builder = builder.filter(col("should_display_on_index").eq(true));
        }
        match query.limit {
            Some(0) => {}
            Some(limit) => builder = builder.limit(limit),
            None => builder = builder.limit(50),
        }
        let rows: Vec<Row> = builder.order_by(col("sequence").desc()).get().await?;
        Ok(rows.into_iter().map(|row| row.result(Vec::new(), true)).collect())
    }

    /// Merges `changes` into the content of the entry with `id`.
    pub(crate) async fn update(&self, id: &str, changes: Map<String, Value>) -> laravel::Result<()> {
        let uuid = parse_uuid(id);
        let Some(row) = self.select().filter(col("uuid").eq(uuid)).first::<Row>().await? else {
            return Ok(());
        };
        let mut content = match serde_json::from_str(&row.content) {
            Ok(Value::Object(content)) => content,
            _ => Map::new(),
        };
        content.extend(changes);
        let encoded = serde_json::to_string(&content).unwrap_or_else(|_| "{}".to_owned());
        self.table(ENTRIES)
            .filter(col("uuid").eq(uuid))
            .update(Values::new().set("content", encoded))
            .await?;
        Ok(())
    }

    /// The monitored tags.
    pub(crate) async fn monitoring(&self) -> laravel::Result<Vec<String>> {
        self.table(MONITORING).order_by("tag").pluck::<String>("tag").await
    }

    /// Starts monitoring `tags`.
    pub(crate) async fn monitor(&self, tags: &[String]) -> laravel::Result<()> {
        let rows: Vec<Values> = tags
            .iter()
            .map(|tag| tag.trim())
            .filter(|tag| !tag.is_empty())
            .map(|tag| Values::new().set("tag", tag.to_owned()))
            .collect();
        if !rows.is_empty() {
            self.table(MONITORING).insert_or_ignore(rows).await?;
        }
        Ok(())
    }

    /// Stops monitoring `tags`.
    pub(crate) async fn stop_monitoring(&self, tags: &[String]) -> laravel::Result<()> {
        self.table(MONITORING)
            .filter(col("tag").is_in(tags.to_vec()))
            .delete()
            .await?;
        Ok(())
    }

    /// Deletes the entries stored before `before`, but exceptions when `keep_exceptions` is set,
    /// a chunk at a time, and returns how many it deleted.
    pub(crate) async fn prune(&self, before: Timestamp, keep_exceptions: bool) -> laravel::Result<u64> {
        self.delete_entries(|query| {
            let query = query.filter(col("created_at").lt(before));
            if keep_exceptions {
                query.filter(col("type").ne(EntryType::Exception.as_str()))
            } else {
                query
            }
        })
        .await
    }

    /// Deletes every entry and monitored tag.
    pub(crate) async fn clear(&self) -> laravel::Result<()> {
        self.delete_entries(|query| query).await?;
        self.table(MONITORING).filter(col("tag").is_not_null()).delete().await?;
        Ok(())
    }

    /// Deletes the entries `scope` selects, and their tags, a chunk at a time.
    async fn delete_entries(&self, scope: impl Fn(Builder) -> Builder) -> laravel::Result<u64> {
        let mut total = 0;
        loop {
            let uuids: Vec<Uuid> = scope(self.table(ENTRIES))
                .order_by("sequence")
                .limit(self.chunk)
                .pluck::<Uuid>("uuid")
                .await?;
            if uuids.is_empty() {
                return Ok(total);
            }
            self.table(TAGS)
                .filter(col("entry_uuid").is_in(uuids.clone()))
                .delete()
                .await?;
            total += self
                .table(ENTRIES)
                .filter(col("uuid").is_in(uuids.clone()))
                .delete()
                .await?;
            if (uuids.len() as u64) < self.chunk {
                return Ok(total);
            }
        }
    }
}
