//! The watchers that record from the framework's events, its error reporter, and its query
//! listener.

pub(crate) mod exceptions;
pub(crate) mod mail;

use laravel::event::Event;
use laravel::queue::events::{JobFailed, JobOutcome, JobProcessed};
use laravel::schedule::TaskResult;
use laravel::schedule::events::{ScheduledTaskFailed, ScheduledTaskFinished};
use serde_json::{Value, json};

use crate::entry::{Entry, EntryType, content, md5};
use crate::layer::current_batch;
use crate::recorder::{Core, Source, is_own, record, store};

/// Records a job once the worker finishes an attempt, and stores the attempt's batch, as the job
/// watcher records `JobProcessed`.
pub(crate) async fn job_processed(event: Event<JobProcessed>) {
    if is_own() {
        return;
    }
    let Some(core) = Core::current() else {
        return;
    };
    let batch = current_batch();
    let job = &event.job;
    let status = match event.outcome {
        JobOutcome::Failed => "failed",
        JobOutcome::Released | JobOutcome::Retrying => "pending",
        _ => "processed",
    };
    let failure = batch
        .as_ref()
        .and_then(|batch| batch.state().failed_jobs.get(&job.id.to_string()).cloned());
    let mut entry = Entry::new(
        EntryType::Job,
        content! {
            "status" => if failure.is_some() { "failed" } else { status },
            "connection" => job.connection,
            "queue" => job.queue,
            "name" => job.name,
            "tries" => job.attempt,
            "timeout" => Value::Null,
            "data" => json!({}),
        },
    );
    if status == "failed" || failure.is_some() {
        entry.content.insert(
            "exception".to_owned(),
            json!({
                "message": failure.unwrap_or_default(),
                "trace": [],
                "line": 0,
                "line_preview": {},
            }),
        );
        entry.add_tags(["failed"]);
    }
    record(entry);
    if let Some(batch) = batch.filter(|batch| batch.source == Source::Job) {
        store(&core, &batch).await;
    }
}

/// Keeps the error a job failed with for good, for its entry.
pub(crate) async fn job_failed(event: Event<JobFailed>) {
    if let Some(batch) = current_batch() {
        batch
            .state()
            .failed_jobs
            .insert(event.job.id.to_string(), event.error.to_string());
    }
}

/// Records a scheduled task that ran, and stores the task's batch, as the schedule watcher does.
pub(crate) async fn task_finished(event: Event<ScheduledTaskFinished>) {
    finish_task(&event.result).await;
}

/// Records a scheduled task whose check, lock, or hook failed.
pub(crate) async fn task_failed(event: Event<ScheduledTaskFailed>) {
    finish_task(&event.result).await;
}

async fn finish_task(result: &TaskResult) {
    if is_own() {
        return;
    }
    let Some(core) = Core::current() else {
        return;
    };
    let task = &result.task;
    let command = match &task.command {
        Some(command) => std::iter::once(command.as_str())
            .chain(task.arguments.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        None => task.name.clone(),
    };
    let description = if task.name == command {
        String::new()
    } else {
        task.name.clone()
    };
    let mut output = result
        .output
        .as_ref()
        .and_then(|output| std::fs::read_to_string(output.path()).ok())
        .map(|output| output.trim().to_owned())
        .unwrap_or_default();
    if let Some(error) = &result.error
        && output.is_empty()
    {
        output = error.to_string();
    }
    record(Entry::new(
        EntryType::ScheduledTask,
        content! {
            "command" => command,
            "description" => description,
            "expression" => task.expression,
            "timezone" => "UTC",
            "user" => Value::Null,
            "output" => output,
        },
    ));
    if let Some(batch) = current_batch().filter(|batch| batch.source == Source::Schedule) {
        store(&core, &batch).await;
    }
}

/// Records a query that ran, from the database's query listener, as the query watcher records
/// `QueryExecuted`.
pub(crate) fn query(info: &laravel::db::QueryInfo) {
    if is_own() {
        return;
    }
    let Some(core) = Core::current() else {
        return;
    };
    let elapsed: std::time::Duration = info.elapsed.into();
    let slow = !core.config.watchers.query.slow.is_zero() && elapsed >= core.config.watchers.query.slow;
    let bindings: Vec<Value> = info
        .bindings
        .iter()
        .map(|binding| match &binding.value {
            Some(value) => Value::String(value.trim_matches('"').to_owned()),
            None => Value::String(format!("<{}>", short_type_name(binding.type_name))),
        })
        .collect();
    let hash = md5(&info.sql);
    let mut entry = Entry::new(
        EntryType::Query,
        content! {
            "connection" => info.connection,
            "driver" => format!("{:?}", info.driver).to_lowercase(),
            "bindings" => bindings,
            "sql" => info.sql,
            "time" => format!("{:.2}", elapsed.as_secs_f64() * 1000.0),
            "slow" => slow,
            "file" => exceptions::relative_path(info.location.file()),
            "line" => info.location.line(),
            "hash" => hash,
        },
    );
    entry.with_family_hash(hash);
    if slow {
        entry.add_tags(["slow"]);
    }
    record(entry);
}

/// The last segment of a type's path, with its generic arguments' last segments.
fn short_type_name(name: &str) -> String {
    let mut short = String::with_capacity(name.len());
    let mut segment = String::new();
    for character in name.chars() {
        match character {
            ':' => segment.clear(),
            '<' | '>' | ',' | ' ' | '&' | '[' | ']' | ';' | '(' | ')' => {
                short.push_str(&segment);
                segment.clear();
                short.push(character);
            }
            _ => segment.push(character),
        }
    }
    short.push_str(&segment);
    short
}

pub(crate) fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_names_are_shortened() {
        assert_eq!(short_type_name("alloc::string::String"), "String");
        assert_eq!(
            short_type_name("core::option::Option<alloc::string::String>"),
            "Option<String>"
        );
        assert_eq!(short_type_name("i64"), "i64");
    }

    #[test]
    fn html_is_escaped() {
        assert_eq!(
            escape_html("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
    }
}
