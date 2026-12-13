//! Request entries: the global middleware that records each request with what it answered and
//! stores its batch, and the `web` and `api` group middleware that finds the request's route,
//! user, and session.

use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use http::HeaderMap;
use http_body::Body as _;
use laravel::axum::body::Body;
use laravel::http::{Middleware, Next, Request, Response};
use serde_json::{Map, Value, json};

use crate::config::matches_any;
use crate::entry::{Entry, EntryType, content};
use crate::layer::current_batch;
use crate::recorder::{Batch, Core, Source, is_own, own, store};

/// What Telescope puts in place of the values it hides.
pub(crate) const HIDDEN: &str = "********";

/// The largest request body whose payload is recorded.
const PAYLOAD_LIMIT: u64 = 1024 * 1024;

/// The global middleware, first in the stack. It records each request with what it answered,
/// and stores the request's batch, which everything recorded while the request was served joins.
pub(crate) struct Requests {
    pub(crate) core: Arc<Core>,
}

/// What the request entry needs from the request, read before the request moves on.
struct Incoming {
    ip: String,
    uri: String,
    method: String,
    headers: HeaderMap,
    payload: Value,
}

impl Middleware for Requests {
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        let core = &self.core;
        let batch = current_batch().filter(|batch| batch.source == Source::Request);
        let Some(batch) = batch.filter(|_| !is_own() && approved(core, &request)) else {
            if let Some(batch) = current_batch().filter(|batch| batch.source == Source::Request) {
                batch.discard();
            }
            return Ok(own(next.run(request)).await);
        };

        let started = Instant::now();
        let payload = if core.config.watchers.request.enabled {
            read_payload(core, &mut request).await?
        } else {
            Value::Object(Map::new())
        };
        let incoming = Incoming {
            ip: request.ip().to_string(),
            uri: request
                .uri()
                .path_and_query()
                .map_or_else(|| "/".to_owned(), |path| path.as_str().to_owned()),
            method: request.method().as_str().to_owned(),
            headers: request.headers().clone(),
            payload,
        };

        let response = next.run(request).await;

        if !core.config.watchers.request.enabled {
            store(core, &batch).await;
            return Ok(response);
        }
        let (response, body) = read_response(core, response).await;
        if let Some(entry) = request_entry(core, &batch, incoming, &response, &body, started) {
            batch.add(entry);
        }
        store(core, &batch).await;

        Ok(response)
    }
}

/// The `web` and `api` group middleware: it notes the request's route and user before the
/// handler runs, and its session once the handler has.
pub(crate) struct Details {
    pub(crate) core: Arc<Core>,
}

impl Middleware for Details {
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        let Some(batch) = current_batch().filter(|batch| batch.source == Source::Request && !is_own()) else {
            return Ok(next.run(request).await);
        };
        if let Some(route) = request.current_route() {
            batch.state().route = Some(route.handler().to_owned());
        }
        if let Some(users) = &self.core.users {
            let (mut parts, body) = request.into_http().into_parts();
            let user = own(users.user(&mut parts)).await;
            request = Request::from_http(http::Request::from_parts(parts, body));
            if let Some(user) = user {
                batch.state().user = Some(user);
            }
        }
        let session = request.session().ok().cloned();

        let response = next.run(request).await;

        if let Some(session) = session {
            batch.state().session = Some(session.all());
        }
        Ok(response)
    }
}

/// Whether Telescope records `request`: not one to the dashboard, its domain, or an ignored path.
fn approved(core: &Core, request: &Request) -> bool {
    let config = &core.config;
    if !config.domain.is_empty() && request.host().split(':').next() == Some(config.domain.as_str()) {
        return false;
    }
    let path = request.path().trim_start_matches('/');
    if !config.only_paths.is_empty() {
        return matches_any(&config.only_paths, path);
    }
    let own = [
        format!("{}*", config.path),
        "telescope-api*".to_owned(),
        "vendor/telescope*".to_owned(),
        "horizon*".to_owned(),
        "vendor/horizon*".to_owned(),
    ];
    !matches_any(&own, path) && !matches_any(&config.ignore_paths, path)
}

fn media_type(headers: &HeaderMap) -> String {
    headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn is_json(media_type: &str) -> bool {
    media_type == "application/json" || media_type.ends_with("+json")
}

/// Reads the request's JSON, form, or plain-text body, with the hidden parameters' values
/// replaced.
async fn read_payload(core: &Core, request: &mut Request) -> laravel::Result<Value> {
    let media_type = media_type(request.headers());
    let readable =
        is_json(&media_type) || media_type == "application/x-www-form-urlencoded" || media_type == "text/plain";
    let length = request
        .header(http::header::CONTENT_LENGTH)
        .and_then(|length| length.parse::<u64>().ok());
    if !readable || !length.is_some_and(|length| length > 0 && length <= PAYLOAD_LIMIT) {
        return Ok(Value::Object(Map::new()));
    }
    request.load_input().await?;
    let raw = request.content().map(Bytes::as_ref).unwrap_or_default();
    Ok(payload(core, &media_type, raw))
}

/// Decodes a request body, with the hidden parameters' values replaced. A plain-text body is
/// kept as it is.
fn payload(core: &Core, media_type: &str, raw: &[u8]) -> Value {
    if raw.is_empty() {
        return Value::Object(Map::new());
    }
    if media_type == "text/plain" {
        return Value::String(String::from_utf8_lossy(raw).into_owned());
    }
    let decoded = if media_type == "application/x-www-form-urlencoded" {
        Value::Object(parse_query(&String::from_utf8_lossy(raw)))
    } else {
        serde_json::from_slice(raw).unwrap_or_else(|_| Value::Object(Map::new()))
    };
    hide_parameters(decoded, &core.config.hidden_request_parameters)
}

/// Decodes `application/x-www-form-urlencoded` text, such as a query string, keeping the last
/// value of each key.
pub(crate) fn parse_query(query: &str) -> Map<String, Value> {
    let decode = |text: &str| {
        let hex = |byte: u8| char::from(byte).to_digit(16).and_then(|digit| u8::try_from(digit).ok());
        let text = text.replace('+', " ");
        let bytes = text.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'%'
                && index + 2 < bytes.len()
                && let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
            {
                decoded.push(high * 16 + low);
                index += 3;
                continue;
            }
            decoded.push(bytes[index]);
            index += 1;
        }
        String::from_utf8_lossy(&decoded).into_owned()
    };
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key), Value::String(decode(value)))
        })
        .collect()
}

/// Replaces the value of each of `parameters` that `data` has, where a parameter may be a dotted
/// path such as `card.number`.
pub(crate) fn hide_parameters(mut data: Value, parameters: &[String]) -> Value {
    for parameter in parameters {
        let path: Vec<&str> = parameter.split('.').collect();
        hide_parameter(&mut data, &path);
    }
    data
}

fn hide_parameter(data: &mut Value, path: &[&str]) {
    let Value::Object(object) = data else {
        return;
    };
    let Some(value) = object.get_mut(path[0]) else {
        return;
    };
    if path.len() == 1 {
        if !value.is_null() && value.as_str() != Some("") {
            *value = Value::String(HIDDEN.to_owned());
        }
        return;
    }
    hide_parameter(value, &path[1..]);
}

/// The headers with each one's values joined, and the hidden headers' values replaced.
fn headers(core: &Core, headers: &HeaderMap) -> Map<String, Value> {
    let mut shown = Map::new();
    for name in headers.keys() {
        let values: Vec<&str> = headers
            .get_all(name)
            .iter()
            .map(|value| value.to_str().unwrap_or("[binary]"))
            .collect();
        shown.insert(name.as_str().to_owned(), Value::String(values.join(", ")));
    }
    for name in &core.config.hidden_request_headers {
        if let Some(value) = shown.get_mut(&name.to_ascii_lowercase()) {
            *value = Value::String(HIDDEN.to_owned());
        }
    }
    shown
}

/// The body the response entry may show: a JSON or plain-text body that fits the size limit,
/// read and put back. Other bodies, such as streams, aren't read.
enum Kept {
    Body(Bytes),
    TooLarge,
    Unread,
}

async fn read_response(core: &Core, response: Response) -> (Response, Kept) {
    let media_type = media_type(response.headers());
    if !(is_json(&media_type) || media_type == "text/plain") {
        return (response, Kept::Unread);
    }
    let limit = core.config.watchers.request.size_limit.saturating_mul(1000);
    let (parts, body) = response.into_http().into_parts();
    match body.size_hint().exact() {
        Some(size) if size > limit => (
            Response::from_http(http::Response::from_parts(parts, body)),
            Kept::TooLarge,
        ),
        Some(size) => match laravel::axum::body::to_bytes(body, usize::try_from(size).unwrap_or(usize::MAX)).await {
            Ok(bytes) => (
                Response::from_http(http::Response::from_parts(parts, Body::from(bytes.clone()))),
                Kept::Body(bytes),
            ),
            Err(_) => (
                Response::from_http(http::Response::from_parts(parts, Body::empty())),
                Kept::Unread,
            ),
        },
        None => (
            Response::from_http(http::Response::from_parts(parts, body)),
            Kept::Unread,
        ),
    }
}

/// Describes what the response answered, as laravel/telescope does: a JSON or plain-text body
/// within the size limit, a redirect, the view that rendered, or `HTML Response`.
fn response_content(core: &Core, batch: &Batch, response: &Response, body: &Kept) -> Value {
    let status = response.status();
    match body {
        Kept::TooLarge => return json!("Purged By Telescope"),
        Kept::Body(bytes) if !bytes.is_empty() => {
            if let Ok(decoded @ (Value::Object(_) | Value::Array(_))) = serde_json::from_slice::<Value>(bytes) {
                return hide_parameters(decoded, &core.config.hidden_response_parameters);
            }
            if media_type(response.headers()) == "text/plain" {
                return Value::String(String::from_utf8_lossy(bytes).into_owned());
            }
        }
        _ => {}
    }
    if status.is_redirection()
        && let Some(location) = response.headers().get(http::header::LOCATION)
    {
        return json!(format!("Redirected to {}", location.to_str().unwrap_or_default()));
    }
    let view = batch
        .state()
        .entries
        .iter()
        .rev()
        .find(|entry| entry.entry_type == EntryType::View)
        .and_then(|entry| entry.content.get("name").cloned());
    if let Some(view) = view {
        return json!({ "view": view, "data": {} });
    }
    let empty = matches!(body, Kept::Body(bytes) if bytes.is_empty())
        || (response.body().size_hint().exact() == Some(0)
            && response.headers().get(http::header::CONTENT_TYPE).is_none());
    if empty {
        return json!("Empty Response");
    }
    json!("HTML Response")
}

/// The request's entry, as laravel/telescope's request watcher records each `RequestHandled`.
fn request_entry(
    core: &Core,
    batch: &Batch,
    incoming: Incoming,
    response: &Response,
    body: &Kept,
    started: Instant,
) -> Option<Entry> {
    let watcher = &core.config.watchers.request;
    let status = response.status().as_u16();
    if watcher
        .ignore_http_methods
        .iter()
        .any(|method| method.eq_ignore_ascii_case(&incoming.method))
        || watcher.ignore_status_codes.contains(&status)
    {
        return None;
    }
    let (route, session) = {
        let state = batch.state();
        (state.route.clone(), state.session.clone())
    };
    let session = session.map_or_else(
        || Value::Object(Map::new()),
        |session| hide_parameters(Value::Object(session), &core.config.hidden_request_parameters),
    );
    let response_content = response_content(core, batch, response, body);

    Some(Entry::new(
        EntryType::Request,
        content! {
            "ip_address" => incoming.ip,
            "uri" => incoming.uri,
            "method" => incoming.method,
            "controller_action" => route,
            "middleware" => Value::Array(Vec::new()),
            "headers" => headers(core, &incoming.headers),
            "payload" => incoming.payload,
            "session" => session,
            "response_headers" => headers(core, response.headers()),
            "response_status" => status,
            "response" => response_content,
            "duration" => started.elapsed().as_millis(),
            "memory" => memory(),
        },
    ))
}

/// The process's peak resident memory, in megabytes, which the dashboard shows as the request's
/// memory usage.
fn memory() -> f64 {
    #[cfg(unix)]
    {
        // SAFETY: getrusage writes only to the struct it's given.
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) } == 0 {
            #[expect(clippy::cast_precision_loss, reason = "memory sizes are far below 2^53")]
            let bytes = usage.ru_maxrss as f64 * if cfg!(target_os = "macos") { 1.0 } else { 1024.0 };
            return (bytes / 1024.0 / 1024.0 * 10.0).round() / 10.0;
        }
    }
    0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_strings_are_decoded() {
        let values = parse_query("tag=Auth%3A1&take=50&before=&name=a+b&bad=%zz&flag");
        assert_eq!(values["tag"], "Auth:1");
        assert_eq!(values["take"], "50");
        assert_eq!(values["before"], "");
        assert_eq!(values["name"], "a b");
        assert_eq!(values["bad"], "%zz");
        assert_eq!(values["flag"], "");
    }

    #[test]
    fn hidden_parameters_are_replaced_at_their_paths() {
        let data = json!({
            "password": "secret",
            "empty": "",
            "card": { "number": "4242", "brand": "visa" },
            "name": "Taylor",
        });
        let hidden = hide_parameters(
            data,
            &[
                "password".to_owned(),
                "card.number".to_owned(),
                "empty".to_owned(),
                "missing.path".to_owned(),
            ],
        );
        assert_eq!(
            hidden,
            json!({
                "password": HIDDEN,
                "empty": "",
                "card": { "number": HIDDEN, "brand": "visa" },
                "name": "Taylor",
            })
        );
    }
}
