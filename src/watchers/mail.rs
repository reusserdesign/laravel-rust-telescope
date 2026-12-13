//! Mail entries, which the mailer's `mail.render` and `mail.send` spans and the log mailer's lines
//! fill in, as the mail watcher records `MessageSent`.

use serde_json::{Map, Value, json};

use crate::entry::{Entry, EntryType, content};
use crate::recorder::{Batch, Core, is_own};

/// What the mailer's spans and the log mailer's lines say about an email.
#[derive(Debug, Default)]
pub(crate) struct MailFields {
    pub(crate) id: String,
    pub(crate) mailer: String,
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) cc: String,
    pub(crate) bcc: String,
    pub(crate) subject: String,
    pub(crate) text: String,
}

/// Starts the entry of an email the mailer is sending.
pub(crate) fn sending(batch: &Batch, fields: &MailFields) {
    if is_own() || !Core::current().is_some_and(|core| core.config.enabled && core.config.watchers.mail.enabled) {
        return;
    }
    let mut state = batch.state();
    if state.stored || state.mails.contains_key(&fields.id) {
        return;
    }
    let mailable = state.mailables.get(&fields.id).cloned().unwrap_or_default();
    let mut entry = Entry::new(
        EntryType::Mail,
        content! {
            "mailable" => mailable,
            "mailer" => fields.mailer,
            "queued" => false,
            "from" => json!({}),
            "replyTo" => Value::Null,
            "to" => json!({}),
            "cc" => Value::Null,
            "bcc" => Value::Null,
            "subject" => "",
            "html" => "",
            "raw" => "",
        },
    );
    let raw = raw_email(&entry.content);
    entry.content.insert("raw".to_owned(), Value::String(raw));
    state.mails.insert(fields.id.clone(), entry.uuid.clone());
    state.entries.push(entry);
}

/// Fills in an email from the log mailer's `Mail logged` line.
pub(crate) fn logged(batch: &Batch, id: &str, fields: &MailFields) {
    update(batch, id, |entry| {
        let content = &mut entry.content;
        content.insert("from".to_owned(), Value::Object(addresses(&fields.from)));
        content.insert("to".to_owned(), Value::Object(addresses(&fields.to)));
        content.insert("cc".to_owned(), none_if_empty(addresses(&fields.cc)));
        content.insert("bcc".to_owned(), none_if_empty(addresses(&fields.bcc)));
        content.insert("subject".to_owned(), Value::String(fields.subject.clone()));
        if content
            .get("html")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .is_empty()
        {
            content.insert(
                "html".to_owned(),
                Value::String(format!("<pre>{}</pre>", super::escape_html(&fields.text))),
            );
        }
        let mut tags = Vec::new();
        for field in ["to", "cc", "bcc"] {
            if let Some(Value::Object(list)) = content.get(field) {
                tags.extend(list.keys().cloned());
            }
        }
        entry.add_tags(tags);
    });
}

/// Fills in an email's HTML from the log mailer's `Mail logged HTML` line.
pub(crate) fn logged_html(batch: &Batch, id: &str, html: &str) {
    update(batch, id, |entry| {
        entry.content.insert("html".to_owned(), Value::String(html.to_owned()));
    });
}

/// Drops the entry of an email the mailer failed to send, since only sent emails are recorded.
pub(crate) fn failed(batch: &Batch, id: &str) {
    let mut state = batch.state();
    if let Some(uuid) = state.mails.remove(id) {
        state.entries.retain(|entry| entry.uuid != uuid);
    }
}

fn update(batch: &Batch, id: &str, change: impl FnOnce(&mut Entry)) {
    let mut state = batch.state();
    let Some(uuid) = state.mails.get(id).cloned() else {
        return;
    };
    if let Some(entry) = state.entries.iter_mut().find(|entry| entry.uuid == uuid) {
        change(entry);
        let raw = raw_email(&entry.content);
        entry.content.insert("raw".to_owned(), Value::String(raw));
    }
}

fn none_if_empty(list: Map<String, Value>) -> Value {
    if list.is_empty() {
        Value::Null
    } else {
        Value::Object(list)
    }
}

/// Reads a list of addresses, such as `Taylor <taylor@example.com>, abigail@example.com`, as
/// Telescope shows them: each address with its name, or `null`.
pub(crate) fn addresses(list: &str) -> Map<String, Value> {
    let mut parsed = Map::new();
    for part in list.split(',').map(str::trim).filter(|part| !part.is_empty()) {
        let (name, address) = match (part.rfind('<'), part.ends_with('>')) {
            (Some(open), true) => (
                part[..open].trim().trim_matches('"').to_owned(),
                part[open + 1..part.len() - 1].to_owned(),
            ),
            _ => (String::new(), part.to_owned()),
        };
        parsed.insert(
            address,
            if name.is_empty() {
                Value::Null
            } else {
                Value::String(name)
            },
        );
    }
    parsed
}

fn address_line(value: Option<&Value>) -> String {
    let Some(Value::Object(list)) = value else {
        return String::new();
    };
    list.iter()
        .map(|(address, name)| match name.as_str() {
            Some(name) if !name.is_empty() => format!("{name} <{address}>"),
            _ => address.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// An `.eml` of the email, for the dashboard's download.
pub(crate) fn raw_email(content: &Map<String, Value>) -> String {
    let mut raw = String::new();
    for (header, field) in [("From", "from"), ("To", "to"), ("Cc", "cc"), ("Bcc", "bcc")] {
        let line = address_line(content.get(field));
        if !line.is_empty() {
            raw.push_str(&format!("{header}: {line}\r\n"));
        }
    }
    let subject = content.get("subject").and_then(Value::as_str).unwrap_or_default();
    raw.push_str(&format!("Subject: {subject}\r\n"));
    raw.push_str("MIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n");
    raw.push_str(content.get("html").and_then(Value::as_str).unwrap_or_default());
    raw
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_keep_their_names() {
        let parsed =
            addresses("Taylor Otwell <taylor@example.com>, abigail@example.com, \"Dries\" <dries@example.com>");
        assert_eq!(
            Value::Object(parsed),
            json!({
                "taylor@example.com": "Taylor Otwell",
                "abigail@example.com": null,
                "dries@example.com": "Dries",
            })
        );
        assert!(addresses("").is_empty());
    }

    #[test]
    fn the_raw_email_has_its_headers_and_body() {
        let content = content! {
            "from" => json!({ "hello@example.com": "Example" }),
            "to" => json!({ "taylor@example.com": null }),
            "cc" => Value::Null,
            "subject" => "Welcome",
            "html" => "<p>Hi</p>",
        };
        let raw = raw_email(&content);
        assert!(raw.starts_with("From: Example <hello@example.com>\r\nTo: taylor@example.com\r\nSubject: Welcome\r\n"));
        assert!(raw.ends_with("\r\n\r\n<p>Hi</p>"));
    }
}
