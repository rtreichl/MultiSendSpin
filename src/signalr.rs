//! The part of SignalR's JSON protocol that the web UI uses: messages from server to browser.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use axum::Json;
use serde_json::{json, Value};
use tokio::sync::broadcast;

/// Ends every message.
const SEPARATOR: char = '\u{1e}';
/// Browsers give up after 30 seconds without a message.
const PING_INTERVAL: Duration = Duration::from_secs(15);

pub struct Hub(broadcast::Sender<Arc<str>>);

impl Default for Hub {
    fn default() -> Self {
        Self(broadcast::channel(256).0)
    }
}

impl Hub {
    #[cfg(test)]
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.0.subscribe()
    }

    pub fn send(&self, target: &str, arguments: &[Value]) {
        if self.0.receiver_count() > 0 {
            let _ = self.0.send(invocation(target, arguments).into());
        }
    }

    /// Serves one browser. `greeting` is built after subscribing, so no change is lost.
    pub async fn serve(&self, mut socket: WebSocket, greeting: impl FnOnce() -> Vec<String>) {
        let Ok(Some(Ok(Message::Text(hello)))) =
            tokio::time::timeout(PING_INTERVAL, socket.recv()).await
        else {
            return;
        };
        let reply = handshake(&hello);
        let refused = reply.is_err();
        let text = reply.unwrap_or_else(|error| json!({ "error": error }).to_string());
        if socket.send(record(&text).into()).await.is_err() || refused {
            return;
        }
        let mut messages = self.0.subscribe();
        for message in greeting() {
            if socket.send(message.into()).await.is_err() {
                return;
            }
        }
        let mut ping = tokio::time::interval(PING_INTERVAL);
        loop {
            let message = tokio::select! {
                message = messages.recv() => match message {
                    Ok(message) => message.to_string(),
                    // Too slow: skip what was lost, the next message is complete again.
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                },
                _ = ping.tick() => record(r#"{"type":6}"#),
                received = socket.recv() => match received {
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                    Some(Ok(_)) => continue,
                },
            };
            if socket.send(message.into()).await.is_err() {
                return;
            }
        }
    }
}

pub async fn negotiate() -> Json<Value> {
    let id = crate::config::new_id();
    Json(json!({
        "negotiateVersion": 1,
        "connectionId": id,
        "connectionToken": id,
        "availableTransports": [{ "transport": "WebSockets", "transferFormats": ["Text"] }],
    }))
}

pub fn invocation(target: &str, arguments: &[Value]) -> String {
    record(&json!({ "type": 1, "target": target, "arguments": arguments }).to_string())
}

fn record(json: &str) -> String {
    format!("{json}{SEPARATOR}")
}

fn handshake(text: &str) -> Result<String, &'static str> {
    let first = text.split(SEPARATOR).next().unwrap_or_default();
    let request: Value = serde_json::from_str(first).map_err(|_| "The handshake is not JSON.")?;
    if request["protocol"] == "json" {
        Ok("{}".into())
    } else {
        Err("Only the JSON protocol is supported.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_end_with_the_separator() {
        assert_eq!(
            invocation("DeviceListChanged", &[]),
            "{\"arguments\":[],\"target\":\"DeviceListChanged\",\"type\":1}\u{1e}"
        );
        // The browser may put its first ping into the same frame.
        let hello = "{\"protocol\":\"json\",\"version\":1}\u{1e}{\"type\":6}\u{1e}";
        assert_eq!(handshake(hello), Ok("{}".into()));
        assert!(handshake("{\"protocol\":\"messagepack\",\"version\":1}\u{1e}").is_err());
        assert!(handshake("hello").is_err());
    }
}
