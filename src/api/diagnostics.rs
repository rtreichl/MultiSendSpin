//! A text report for bug reports. Network addresses and tokens are removed.

use std::convert::Infallible;
use std::fmt::Write;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::response::sse::{Event, Sse};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use base64::Engine;
use regex::Regex;
use serde_json::json;
use tokio::sync::mpsc;

use super::logs::attachment;
use super::Shared;
use crate::app::App;

const SECTIONS: [&str; 6] = [
    "Summary",
    "Host",
    "PulseAudio",
    "USB Devices",
    "Player States",
    "Config Files",
];

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/diagnostics/stream", get(stream))
        .route("/diagnostics/download", get(download))
}

/// Shows the progress while the report is collected.
async fn stream(State(app): Shared) -> impl IntoResponse {
    let (events, mut received) = mpsc::channel::<Event>(SECTIONS.len() + 1);
    tokio::spawn(async move {
        let mut report = String::new();
        for (index, name) in SECTIONS.iter().enumerate() {
            let progress = json!({ "current": index + 1, "total": SECTIONS.len(), "phase": name });
            let event = Event::default()
                .event("progress")
                .data(progress.to_string());
            if events.send(event).await.is_err() {
                return;
            }
            report += &section(&app, name).await;
        }
        let data = base64::engine::general_purpose::STANDARD.encode(report);
        let _ = events
            .send(Event::default().event("complete").data(data))
            .await;
    });
    Sse::new(futures_util::stream::poll_fn(move |context| {
        received
            .poll_recv(context)
            .map(|event| event.map(Ok::<_, Infallible>))
    }))
}

async fn download(State(app): Shared) -> impl IntoResponse {
    let mut report = String::new();
    for name in SECTIONS {
        report += &section(&app, name).await;
    }
    let time = jiff::Timestamp::now().strftime("%Y-%m-%d-%H%M%S");
    (
        attachment(&format!("multisendspin-diagnostics-{time}.txt")),
        report,
    )
}

async fn section(app: &App, name: &str) -> String {
    let mut text = String::new();
    let mut commands: &[&[&str]] = &[];
    match name {
        "Summary" => {
            let _ = writeln!(
                text,
                "Version: {}\nBuild: {}\nEnvironment: {}\nMock hardware: {}\nPlayers: {}\nDevices: {}",
                app.env.version,
                app.env.build,
                app.env.name(),
                app.env.mock,
                app.players.views(app).len(),
                app.devices.list().len(),
            );
        }
        "Host" => {
            commands = &[
                &["uname", "-a"],
                &["cat", "/etc/os-release"],
                &["head", "-n", "3", "/proc/meminfo"],
                &["cat", "/proc/asound/cards"],
            ];
        }
        "PulseAudio" => {
            commands = &[
                &["pactl", "info"],
                &["pactl", "list", "cards"],
                &["pactl", "list", "sinks"],
                &["pactl", "list", "short", "modules"],
                &["pactl", "list", "short", "sink-inputs"],
            ];
        }
        "USB Devices" => commands = &[&["lsusb"]],
        "Player States" => {
            for player in app.players.views(app) {
                let _ = writeln!(text, "{player:#}");
            }
        }
        _ => {
            for file in ["players", "devices", "settings", "onboarding"] {
                let path = app.env.config_dir.join(file).with_extension("yaml");
                let content =
                    std::fs::read_to_string(&path).unwrap_or_else(|error| error.to_string());
                let _ = writeln!(text, "--- {file}.yaml ---\n{content}");
            }
        }
    }
    for command in commands {
        let _ = writeln!(
            text,
            "--- {} ---\n{}",
            command.join(" "),
            output(command).await
        );
    }
    format!("=== {} ===\n\n{}\n", name.to_uppercase(), redact(&text))
}

async fn output(command: &[&str]) -> String {
    let running = tokio::process::Command::new(command[0])
        .args(&command[1..])
        .env("LC_ALL", "C.UTF-8")
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(10), running).await {
        Err(_) => "(no answer)".into(),
        Ok(Err(error)) => format!("({error})"),
        Ok(Ok(output)) => {
            String::from_utf8_lossy(&output.stdout).into_owned()
                + &String::from_utf8_lossy(&output.stderr)
        }
    }
}

fn redact(text: &str) -> String {
    let address = Regex::new(r"\b\d{1,3}(\.\d{1,3}){3}\b").expect("valid pattern");
    let token = Regex::new(r"(?i)(SUPERVISOR_TOKEN|Cookie)([=:]\s*)\S+").expect("valid pattern");
    let text = address.replace_all(text, "[IP removed]");
    token.replace_all(&text, "$1$2[removed]").into_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn addresses_and_tokens_are_removed() {
        assert_eq!(
            super::redact("server: ws://192.168.1.10:8927/sendspin 17.0\nCookie: 44af:177f"),
            "server: ws://[IP removed]:8927/sendspin 17.0\nCookie: [removed]"
        );
    }
}
