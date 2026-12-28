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

const SECTIONS: [&str; 5] = [
    "Summary",
    "Host",
    "PulseAudio",
    "USB Devices",
    "Player States",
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
                let summary = json!({
                    "name": player["name"],
                    "device": player["device"],
                    "state": player["state"],
                    "volume": player["volume"],
                    "delayMs": player["delayMs"],
                });
                let _ = writeln!(text, "{summary:#}");
            }
        }
        _ => unreachable!(),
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
    let url = Regex::new(r"(?i)\b(?:https?|wss?)://\S+").expect("valid pattern");
    let text = url.replace_all(text, "[URL removed]");
    let text = address.replace_all(&text, "[IP removed]");
    token.replace_all(&text, "$1$2[removed]").into_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn addresses_and_tokens_are_removed() {
        assert_eq!(
            super::redact("server: wss://user:example@host/sendspin?token=sample 192.168.1.10\nCookie: 44af:177f"),
            "server: [URL removed] [IP removed]\nCookie: [removed]"
        );
    }

    #[tokio::test]
    async fn diagnostics_omit_player_configuration_and_connection_secrets() {
        let (dir, app) = crate::line_in::tests::mock_app();
        let new = crate::player::NewPlayer {
            name: "Kitchen".into(),
            device: String::new(),
            server: Some("ws://127.0.0.1:1/private-test-path?token=sample-token".into()),
            volume: 35,
            delay_ms: 0,
            advertised_format: None,
            buffer_size_ms: 100,
        };
        app.players.create(&app, new, None).await.unwrap();
        let mut report = String::new();
        for section in super::SECTIONS {
            report += &super::section(&app, section).await;
        }
        app.players.stop_all().await;
        std::fs::remove_dir_all(dir).unwrap();
        assert!(report.contains("Kitchen"));
        for private in [
            "private-test-path",
            "sample-token",
            "players.yaml",
            "serverUrl",
        ] {
            assert!(!report.contains(private), "found {private} in diagnostics");
        }
    }
}
