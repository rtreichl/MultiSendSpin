//! Keeps recent log entries for the web UI.

use std::collections::VecDeque;
use std::fmt::{Debug, Write};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::Serialize;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

use crate::signalr::Hub;

const MAX_ENTRIES: usize = 2000;

#[derive(Clone, Serialize)]
pub struct Entry {
    pub timestamp: String,
    pub level: &'static str,
    pub category: &'static str,
    pub message: String,
    /// The UI shows this field, but errors are already part of the message.
    pub exception: Option<String>,
}

#[derive(Default)]
pub struct Logs {
    entries: Mutex<VecDeque<Entry>>,
    pub hub: Hub,
}

impl Logs {
    pub fn clear(&self) {
        self.entries.lock().clear();
    }

    /// Entries that match, oldest first.
    pub fn find(&self, level: &str, category: &str, search: &str) -> Vec<Entry> {
        let search = search.to_lowercase();
        let least = severity(level);
        self.entries
            .lock()
            .iter()
            .filter(|entry| severity(entry.level) >= least)
            .filter(|entry| category.is_empty() || entry.category.eq_ignore_ascii_case(category))
            .filter(|entry| search.is_empty() || entry.message.to_lowercase().contains(&search))
            .cloned()
            .collect()
    }
}

fn severity(level: &str) -> u8 {
    match level.to_lowercase().as_str() {
        "information" => 2,
        "warning" => 3,
        "error" => 4,
        _ => 1,
    }
}

pub struct LogLayer(pub Arc<Logs>);

impl<S: Subscriber> Layer<S> for LogLayer {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let mut text = Text::default();
        event.record(&mut text);
        let meta = event.metadata();
        let entry = Entry {
            timestamp: jiff::Timestamp::now().to_string(),
            level: match *meta.level() {
                Level::ERROR => "Error",
                Level::WARN => "Warning",
                Level::INFO => "Information",
                _ => "Debug",
            },
            category: category(text.target.as_deref().unwrap_or(meta.target())),
            message: text.message,
            exception: None,
        };
        self.0.hub.send("LogEntry", &[serde_json::json!(entry)]);
        let mut entries = self.0.entries.lock();
        if entries.len() == MAX_ENTRIES {
            entries.pop_front();
        }
        entries.push_back(entry);
    }
}

fn category(target: &str) -> &'static str {
    let Some(module) = target.strip_prefix("multisendspin::") else {
        return if target.starts_with("multisendspin") {
            "System"
        } else {
            "SDK"
        };
    };
    match module.split("::").next().unwrap_or_default() {
        "player" => "Player",
        "devices" | "audio" => "Audio",
        "api" | "error" => "API",
        "config" => "Config",
        _ => "System",
    }
}

#[derive(Default)]
struct Text {
    message: String,
    /// Set for entries from libraries that use the `log` crate.
    target: Option<String>,
}

impl Visit for Text {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "message" => self.message.push_str(value),
            "log.target" => self.target = Some(value.into()),
            _ => {}
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        }
    }
}
