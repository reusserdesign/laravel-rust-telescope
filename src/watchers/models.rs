//! Model entries, from the model events of the types
//! [`Telescope::watch_model`](crate::Telescope::watch_model) names.

use std::any::type_name;

use laravel::db::Value as Column;
use laravel::event::Event;
use laravel::model::{Created, Deleted, Model, Updated};
use serde_json::{Map, Value, json};

use crate::entry::{Entry, EntryType, content};
use crate::recorder::{Core, is_own, record};

pub(crate) async fn created<M: Model>(event: Event<Created<M>>) {
    changed(&event.model, "created", None);
}

pub(crate) async fn updated<M: Model>(event: Event<Updated<M>>) {
    let changes: Map<String, Value> = event
        .changes
        .iter()
        .map(|change| (change.column.to_owned(), json_of(&change.new)))
        .collect();
    changed(&event.model, "updated", Some(changes));
}

pub(crate) async fn deleted<M: Model>(event: Event<Deleted<M>>) {
    changed(&event.model, "deleted", None);
}

/// Records a model's change, as the model watcher records Eloquent's events.
fn changed<M: Model>(model: &M, action: &str, changes: Option<Map<String, Value>>) {
    if is_own() {
        return;
    }
    let Some(core) = Core::current() else {
        return;
    };
    if !core.config.watchers.model.events.iter().any(|event| event == action) {
        return;
    }
    let formatted = format_model(model);
    let mut content = content! { "action" => action, "model" => formatted };
    if let Some(changes) = changes.filter(|changes| !changes.is_empty()) {
        content.insert("changes".to_owned(), Value::Object(changes));
    }
    let mut entry = Entry::new(EntryType::Model, content);
    entry.add_tags([formatted]);
    record(entry);
}

/// Names a model by its type and key, such as `app::models::User:1`, as `FormatModel` does.
pub(crate) fn format_model<M: Model>(model: &M) -> String {
    let key = M::META.key.name();
    let value = M::META
        .columns
        .iter()
        .find(|field| field.name == key)
        .map(|field| match json_of(&(field.value)(model)) {
            Value::String(text) => text,
            value => value.to_string(),
        })
        .unwrap_or_default();
    format!("{}:{value}", type_name::<M>())
}

/// A column's value as JSON.
pub(crate) fn json_of(value: &Column<'_>) -> Value {
    match value {
        Column::Boolean(value) => json!(value),
        Column::SmallInteger(value) => json!(value),
        Column::Integer(value) => json!(value),
        Column::BigInteger(value) => json!(value),
        Column::UnsignedInteger(value) => json!(value),
        Column::Real(value) => json!(value),
        Column::Double(value) => json!(value),
        Column::Text(value) => json!(value.as_deref()),
        Column::Binary(value) => value.as_ref().map_or(Value::Null, |_| json!("<binary>")),
        Column::Date(value) => value.map_or(Value::Null, |value| json!(value.to_string())),
        Column::Time(value) => value.map_or(Value::Null, |value| json!(value.to_string())),
        Column::DateTime(value) => value.map_or(Value::Null, |value| json!(value.to_string())),
        Column::Timestamp(value) => value.map_or(Value::Null, |value| json!(value.to_string())),
        Column::Uuid(value) => value.map_or(Value::Null, |value| json!(value.to_string())),
        Column::Ulid(value) => value.as_ref().map_or(Value::Null, |value| json!(value.to_string())),
        _ => json!(format!("{value:?}")),
    }
}
