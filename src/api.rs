//! The dashboard's JSON API, whose paths and answers are laravel/telescope's.

use std::time::Duration;

use laravel::http::header::{CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use laravel::http::{HeaderValue, Json, NoContent, Request, Response};
use laravel::view::Html;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::entry::{EntryType, md5};
use crate::recorder::{Core, DUMP_KEY, own, paused, set_paused};
use crate::storage::{EntryQuery, StoredEntry};

fn core() -> laravel::Result<std::sync::Arc<Core>> {
    Core::current().ok_or_else(|| laravel::abort(404))
}

/// What the dashboard says about a watcher: `disabled`, `paused`, `off`, or `enabled`, as
/// laravel/telescope's `EntryController` says.
async fn status(core: &Core, entry_type: EntryType) -> &'static str {
    if !core.config.enabled {
        "disabled"
    } else if paused().await {
        "paused"
    } else if !core.config.watchers.enabled(entry_type) {
        "off"
    } else {
        "enabled"
    }
}

/// The request's JSON body, or nothing.
async fn body<T: for<'de> Deserialize<'de> + Default>(request: &mut Request) -> T {
    if request.load_input().await.is_err() {
        return T::default();
    }
    request
        .content()
        .and_then(|content| serde_json::from_slice(content).ok())
        .unwrap_or_default()
}

/// Treats the text JavaScript sends for a missing value as none.
fn present(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && *value != "undefined" && *value != "null")
        .map(str::to_owned)
}

#[derive(Debug, Default, Deserialize)]
struct ListBody {
    #[serde(default)]
    uuids: Vec<String>,
}

/// The dashboard's list parameters: `tag`, `before`, `take`, `family_hash`, and `batch_id` from
/// the query string, and `uuids` from the body.
async fn query_of(request: &mut Request, entry_type: EntryType) -> EntryQuery {
    let values = crate::request::parse_query(request.uri().query().unwrap_or_default());
    let mut query = EntryQuery::new().of_type(entry_type);
    query.tag = present(values.get("tag"));
    query.family_hash = present(values.get("family_hash"));
    query.batch_id = present(values.get("batch_id"));
    query.before = present(values.get("before")).and_then(|before| before.parse().ok());
    query.limit = present(values.get("take"))
        .and_then(|take| take.parse::<u64>().ok())
        .filter(|take| *take > 0);
    query.uuids = body::<ListBody>(request).await.uuids;
    query
}

/// The handler that lists entries of `entry_type`.
pub(crate) async fn index(entry_type: EntryType, mut request: Request) -> laravel::Result<Json<Value>> {
    let core = core()?;
    let mut entries = Vec::new();
    if core.config.watchers.enabled(entry_type) {
        let query = query_of(&mut request, entry_type).await;
        entries = own(core.repository().get(&query)).await?;
    }
    if entry_type == EntryType::Dump {
        // The dump watcher records while the dumps screen is open, as laravel/telescope's does.
        let _ = own(laravel::cache::put(DUMP_KEY, true, Duration::from_secs(4))).await;
    }
    Ok(Json(
        json!({ "entries": entries, "status": status(&core, entry_type).await }),
    ))
}

fn entry_id(request: &Request) -> String {
    request.route("telescopeEntryId").unwrap_or_default().to_owned()
}

/// The entry with `id` and the entries of its batch.
async fn entry_with_batch(core: &Core, id: &str) -> laravel::Result<(StoredEntry, Vec<StoredEntry>)> {
    let repository = core.repository();
    let entry = own(repository.find(id)).await?.ok_or_else(|| laravel::abort(404))?;
    let batch = own(repository.get(&EntryQuery::new().batch(entry.batch_id.clone()).limit(0))).await?;
    Ok((entry, batch))
}

/// The handler that shows an entry of `entry_type`, with the other entries of its batch.
pub(crate) async fn show(entry_type: EntryType, request: Request) -> laravel::Result<Json<Value>> {
    let core = core()?;
    let (entry, batch) = entry_with_batch(&core, &entry_id(&request)).await?;
    if entry_type == EntryType::Job {
        return show_job(&core, entry).await;
    }
    if entry.entry_type != entry_type.as_str() {
        return Err(laravel::abort(404));
    }
    Ok(Json(json!({ "entry": with_avatar(entry), "batch": batch })))
}

/// A job, with the entries of the batch it ran in, or `null`.
async fn show_job(core: &Core, entry: StoredEntry) -> laravel::Result<Json<Value>> {
    if entry.entry_type != EntryType::Job.as_str() {
        return Err(laravel::abort(404));
    }
    let batch = match entry.content.get("updated_batch_id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => {
            json!(own(core.repository().get(&EntryQuery::new().batch(id).limit(0))).await?)
        }
        _ => Value::Null,
    };
    Ok(Json(json!({ "entry": entry, "batch": batch })))
}

/// Adds the Gravatar of the entry's user, as laravel/telescope's `Avatar` does.
fn with_avatar(mut entry: StoredEntry) -> StoredEntry {
    if let Some(Value::Object(user)) = entry.content.get_mut("user")
        && let Some(email) = user
            .get("email")
            .and_then(Value::as_str)
            .filter(|email| !email.is_empty())
    {
        let avatar = format!("https://www.gravatar.com/avatar/{}?s=200", md5(&email.to_lowercase()));
        user.insert("avatar".to_owned(), Value::String(avatar));
    }
    entry
}

#[derive(Debug, Default, Deserialize)]
struct Resolve {
    #[serde(default)]
    resolved_at: Option<String>,
}

/// Marks an exception resolved when the body's `resolved_at` is `now`.
pub(crate) async fn resolve_exception(mut request: Request) -> laravel::Result<Json<Value>> {
    let core = core()?;
    let id = entry_id(&request);
    let entry = own(core.repository().find(&id))
        .await?
        .filter(|entry| entry.entry_type == EntryType::Exception.as_str())
        .ok_or_else(|| laravel::abort(404))?;
    if body::<Resolve>(&mut request).await.resolved_at.as_deref() == Some("now") {
        let resolved = crate::entry::now().strftime("%Y-%m-%d %H:%M:%S").to_string();
        let mut changes = Map::new();
        changes.insert("resolved_at".to_owned(), Value::String(resolved));
        own(core.repository().update(&entry.id, changes)).await?;
    }
    let (entry, batch) = entry_with_batch(&core, &entry.id).await?;
    Ok(Json(json!({ "entry": entry, "batch": batch })))
}

/// An email's HTML, sandboxed.
pub(crate) async fn mail_preview(request: Request) -> laravel::Result<Response> {
    let core = core()?;
    let entry = own(core.repository().find(&entry_id(&request)))
        .await?
        .ok_or_else(|| laravel::abort(404))?;
    let html = entry.content.get("html").and_then(Value::as_str).unwrap_or_default();
    let mut response = Response::new(Html::raw(html));
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/html; charset=UTF-8"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox allow-popups allow-popups-to-escape-sandbox"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Ok(response)
}

/// An email as an `.eml` file.
pub(crate) async fn mail_download(request: Request) -> laravel::Result<Response> {
    let core = core()?;
    let entry = own(core.repository().find(&entry_id(&request)))
        .await?
        .ok_or_else(|| laravel::abort(404))?;
    let raw = entry
        .content
        .get("raw")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut response = Response::new(raw);
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("message/rfc822"));
    if let Ok(disposition) = HeaderValue::from_str(&format!("attachment; filename=\"mail-{}.eml\"", entry.id)) {
        headers.insert(CONTENT_DISPOSITION, disposition);
    }
    Ok(response)
}

/// The monitored tags.
pub(crate) async fn monitored_tags() -> laravel::Result<Json<Value>> {
    let core = core()?;
    let tags = own(core.repository().monitoring()).await?;
    Ok(Json(json!({ "tags": tags })))
}

#[derive(Debug, Default, Deserialize)]
struct Tag {
    #[serde(default)]
    tag: String,
}

/// Starts monitoring the body's tag.
pub(crate) async fn monitor_tag(mut request: Request) -> laravel::Result<NoContent> {
    let core = core()?;
    let tag = body::<Tag>(&mut request).await.tag;
    own(core.repository().monitor(&[tag])).await?;
    Ok(NoContent)
}

/// Stops monitoring the body's tag.
pub(crate) async fn stop_monitoring_tag(mut request: Request) -> laravel::Result<NoContent> {
    let core = core()?;
    let tag = body::<Tag>(&mut request).await.tag;
    own(core.repository().stop_monitoring(&[tag])).await?;
    Ok(NoContent)
}

/// Pauses recording, or resumes it.
pub(crate) async fn toggle_recording() -> laravel::Result<NoContent> {
    set_paused(!paused().await).await?;
    Ok(NoContent)
}

/// Deletes every entry.
pub(crate) async fn clear_entries() -> laravel::Result<NoContent> {
    let core = core()?;
    own(core.repository().clear()).await?;
    Ok(NoContent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascripts_missing_values_are_none() {
        assert_eq!(present(Some(&json!("undefined"))), None);
        assert_eq!(present(Some(&json!("null"))), None);
        assert_eq!(present(Some(&json!(""))), None);
        assert_eq!(present(Some(&json!("abc"))), Some("abc".to_owned()));
    }
}
