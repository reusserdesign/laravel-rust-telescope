//! Exception entries, from the errors the application reports.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::entry::{Entry, EntryType, content, md5};
use crate::recorder::{Core, is_own, record};

/// The reporter: records every error the application reports, as the exception watcher records
/// each logged exception.
pub(crate) fn report(error: &laravel::Error) {
    if is_own() {
        return;
    }
    let Some(core) = Core::current() else {
        return;
    };
    if !core.config.enabled {
        return;
    }
    record(entry(error));
}

/// The exception entry for `error`.
pub(crate) fn entry(error: &laravel::Error) -> Entry {
    let (message, location) = message_and_location(error);
    let frames = error
        .backtrace()
        .map(|trace| parse_backtrace(&trace.to_string()))
        .unwrap_or_default();
    let (file, line) = location
        .or_else(|| {
            frames
                .iter()
                .find(|frame| is_application_file(&frame.file))
                .or_else(|| frames.first())
                .map(|frame| (frame.file.clone(), frame.line))
        })
        .unwrap_or_default();
    let mut trace: Vec<Value> = Vec::new();
    if !file.is_empty() {
        trace.push(json!({ "file": relative_path(&file), "line": line }));
    }
    trace.extend(
        frames
            .iter()
            .filter(|frame| !frame.file.is_empty())
            .map(|frame| json!({ "file": relative_path(&frame.file), "line": frame.line, "function": frame.function })),
    );
    let class = error.type_name();
    let hash = if file.is_empty() {
        md5(&format!("{class}{message}"))
    } else {
        md5(&format!("{}{line}", relative_path(&file)))
    };

    let mut entry = Entry::new(
        EntryType::Exception,
        content! {
            "class" => class,
            "file" => relative_path(&file),
            "line" => line,
            "message" => message,
            "context" => Value::Null,
            "trace" => trace,
            "line_preview" => line_preview(&file, line),
        },
    );
    entry.with_family_hash(hash);
    entry.reportable = true;
    entry
}

/// The error's message, and where it happened when the error knows. A panic's message starts
/// with where it happened: `panic at src/main.rs:3:9: the message`.
fn message_and_location(error: &laravel::Error) -> (String, Option<(String, u32)>) {
    let mut message = error.to_string();
    let mut location = error
        .location()
        .map(|location| (location.file().to_owned(), location.line()));
    if let Some(rest) = message.strip_prefix("panic at ")
        && let Some((at, text)) = rest.split_once(": ")
    {
        let mut parts = at.rsplitn(3, ':');
        let (_column, line, file) = (parts.next(), parts.next(), parts.next());
        if let (Some(file), Some(line)) = (file, line.and_then(|line| line.parse().ok())) {
            location.get_or_insert((file.to_owned(), line));
            message = text.to_owned();
        }
    } else if let Some(rest) = message.strip_prefix("panic: ") {
        message = rest.to_owned();
    }
    (message, location)
}

/// One frame of a backtrace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Frame {
    pub(crate) function: String,
    pub(crate) file: String,
    pub(crate) line: u32,
}

/// Reads a backtrace as `std::backtrace::Backtrace` writes it, leaving out the frames of the
/// standard library, the runtime, and this package.
pub(crate) fn parse_backtrace(trace: &str) -> Vec<Frame> {
    let mut frames = Vec::new();
    let mut lines = trace.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((number, function)) = line.trim().split_once(": ") else {
            continue;
        };
        if number.parse::<usize>().is_err() {
            continue;
        }
        let mut frame = Frame {
            function: function.trim().to_owned(),
            file: String::new(),
            line: 0,
        };
        if let Some(at) = lines.peek().and_then(|next| next.trim().strip_prefix("at ")) {
            let mut parts = at.rsplitn(3, ':');
            let (_column, line, file) = (parts.next(), parts.next(), parts.next());
            if let (Some(file), Some(line)) = (file, line.and_then(|line| line.parse().ok())) {
                frame.file = file.to_owned();
                frame.line = line;
            }
            lines.next();
        }
        let skipped = [
            "std::",
            "core::",
            "alloc::",
            "tokio::",
            "laravel_telescope::",
            "__rust",
            "<",
        ]
        .iter()
        .any(|prefix| frame.function.starts_with(prefix))
            || frame.file.starts_with("/rustc/");
        if !skipped {
            frames.push(frame);
        }
    }
    frames
}

/// The application's base path, when the code runs in the application.
fn base_path() -> Option<PathBuf> {
    laravel::context::Context::current()?;
    Some(laravel::config().app.base_path.clone())
}

/// Whether `file` is in the application's own code, rather than a dependency's.
fn is_application_file(file: &str) -> bool {
    if file.is_empty() || file.contains("/registry/src/") || file.contains("/git/checkouts/") {
        return false;
    }
    let base = base_path().unwrap_or_default();
    let base = base.to_string_lossy();
    Path::new(file).is_relative() || (!base.is_empty() && file.starts_with(&format!("{base}/")))
}

/// `file` relative to the application's base path, and a dependency's from its crate's
/// directory, as Laravel for Rust writes an error's location.
pub(crate) fn relative_path(file: &str) -> String {
    if let Some(base) = base_path() {
        let base = base.to_string_lossy();
        if !base.is_empty()
            && let Some(relative) = file.strip_prefix(&format!("{base}/"))
        {
            return relative.to_owned();
        }
    }
    if let Some((_, path)) = file.split_once("/registry/src/") {
        return path.split_once('/').map_or(path, |(_, path)| path).to_owned();
    }
    file.to_owned()
}

/// The lines around `line` of `file`, keyed by their numbers, as `ExceptionContext::get` reads
/// them: from ten lines before to nine after.
pub(crate) fn line_preview(file: &str, line: u32) -> Map<String, Value> {
    let mut preview = Map::new();
    if file.is_empty() || line == 0 {
        return preview;
    }
    let path = Path::new(file);
    let path = if path.is_relative() {
        base_path().unwrap_or_default().join(path)
    } else {
        path.to_path_buf()
    };
    let Ok(source) = std::fs::read_to_string(path) else {
        return preview;
    };
    let first = (line as usize).saturating_sub(10);
    for (index, text) in source.lines().enumerate().skip(first).take(20) {
        preview.insert((index + 1).to_string(), Value::String(text.to_owned()));
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backtraces_leave_out_the_runtime() {
        let trace = "   0: std::backtrace::Backtrace::capture\n             at /rustc/abc/library/std/src/backtrace.rs:296:22\n   1: app::orders::ship\n             at ./src/orders.rs:12:5\n   2: tokio::runtime::park\n";
        let frames = parse_backtrace(trace);
        assert_eq!(
            frames,
            vec![Frame {
                function: "app::orders::ship".to_owned(),
                file: "./src/orders.rs".to_owned(),
                line: 12,
            }]
        );
    }

    #[test]
    fn dependency_paths_start_at_their_crate() {
        assert_eq!(
            relative_path("/home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/laravel-rust-0.3.0/src/db.rs"),
            "laravel-rust-0.3.0/src/db.rs"
        );
    }

    #[test]
    fn the_preview_has_twenty_lines_around_the_line() {
        let preview = line_preview(file!(), 30);
        assert_eq!(preview.len(), 20);
        assert!(preview.contains_key("21"));
        assert!(preview.contains_key("40"));
        assert!(line_preview("", 3).is_empty());
    }
}
