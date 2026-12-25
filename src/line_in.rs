//! Audio inputs that Music Assistant can listen to.
//!
//! Each one is a Sendspin client of its own with the source role. It records only while the
//! server asks for it, and only after the user allowed the input in Music Assistant.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use sendspin::protocol::messages::{
    Activity, GoodbyeReason, Message, ServerActivate, Signal, SourceCommandType, SourceFormat,
    SourceState,
};
use sendspin::{FileStore, ProtocolClientBuilder};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::app::App;
use crate::audio::capture::{Capture, BIT_DEPTH, CHANNELS, RATE};
use crate::audio::pactl::{self, Source};
use crate::config::{self, LineInConfig, YamlFile};
use crate::discovery;
use crate::error::{Error, Result};
use crate::player::{self, session, StopReason, Task};

const ROLE: &str = "source@v1";
const MOCK_INPUT: &str = "mock.line-in";
const CHECK_INTERVAL: Duration = Duration::from_secs(5);
const FIRST_PAUSE: Duration = Duration::from_secs(5);
const MAX_PAUSE: Duration = Duration::from_secs(60);
/// A server that takes this long to accept 20 ms of audio is gone.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

const CONNECTING: &str = "Connecting";
const NOT_ALLOWED: &str = "Allow in Music Assistant";
const READY: &str = "Ready";
const STREAMING: &str = "Streaming";
const NO_INPUT: &str = "Input unavailable - retrying";
const NO_CONNECTION: &str = "Connection failed - retrying";
const DISCONNECTED: &str = "Disconnected - retrying";
const NO_AUDIO: &str = "Capture failed - retrying";

type Status = Arc<Mutex<&'static str>>;

/// What the web UI shows and the details for the log.
struct Failure(&'static str, String);

struct Running {
    status: Status,
    task: Task,
}

pub struct LineIns {
    saved: YamlFile<Vec<LineInConfig>>,
    /// By identity. Locked while an input is added or removed.
    running: tokio::sync::Mutex<HashMap<String, Running>>,
}

impl LineIns {
    pub fn new(dir: &std::path::Path) -> Self {
        let saved = YamlFile::<Vec<LineInConfig>>::load(dir, "line-ins.yaml");
        if saved.read(|entries| config::normalize_line_ins(&mut entries.clone())) {
            if let Err(error) = saved.update(|entries| config::normalize_line_ins(entries)) {
                tracing::error!("{error}");
            }
        }
        Self {
            saved,
            running: Default::default(),
        }
    }

    pub async fn start(&self, app: &Arc<App>) {
        let mut running = self.running.lock().await;
        for entry in self.saved.read(Clone::clone) {
            running.insert(entry.identity_id.clone(), launch(app, entry));
        }
    }

    pub async fn stop(&self) {
        let mut stopping = tokio::task::JoinSet::new();
        for (_, line_in) in self.running.lock().await.drain() {
            stopping.spawn(line_in.task.end(StopReason::Shutdown));
        }
        stopping.join_all().await;
    }

    pub async fn views(&self) -> Vec<Value> {
        let running = self.running.lock().await;
        self.saved.read(|entries| {
            let view = |entry: &LineInConfig| {
                let status = running.get(&entry.identity_id);
                json!({
                    "id": entry.identity_id,
                    "name": entry.name,
                    "device": entry.device,
                    "status": status.map_or(CONNECTING, |line_in| *line_in.status.lock()),
                    // The C# version pairs with a PIN, see docs/phase4.md.
                    "pin": null,
                    "gesture": false,
                })
            };
            entries.iter().map(view).collect()
        })
    }

    pub async fn add(
        &self,
        app: &Arc<App>,
        name: &str,
        device: &str,
        server: Option<&str>,
    ) -> Result<()> {
        let (name, server) = valid(name, server)?;
        let inputs = inputs(app).await?;
        if !inputs.iter().any(|input| input.id == device) {
            return Err(Error::bad_request(
                "Input unavailable. Refresh the input list.",
            ));
        }
        let entry = LineInConfig {
            identity_id: config::new_id(),
            name,
            device: device.into(),
            server,
        };
        let mut running = self.running.lock().await;
        if self.saved.read(|entries| is_taken(entries, &entry)) {
            return Err(Error::conflict("That name or input is already in use."));
        }
        self.saved.update(|entries| entries.push(entry.clone()))?;
        tracing::info!("Line-in '{}' added for {}", entry.name, entry.device);
        running.insert(entry.identity_id.clone(), launch(app, entry));
        Ok(())
    }

    pub async fn delete(&self, app: &App, id: &str) -> Result<()> {
        let mut running = self.running.lock().await;
        let position =
            |entries: &Vec<LineInConfig>| entries.iter().position(|e| e.identity_id == id);
        let Some(index) = self.saved.read(position) else {
            return Err(Error::not_found("Line-in not found"));
        };
        let entry = self.saved.update(|entries| entries.remove(index))?;
        if let Some(line_in) = running.remove(id) {
            line_in.task.end(StopReason::User).await;
        }
        player::forget_identity(app, id);
        tracing::info!("Line-in '{}' deleted", entry.name);
        Ok(())
    }
}

/// What can be recorded, without the monitors of the outputs.
pub async fn inputs(app: &App) -> Result<Vec<Source>> {
    if app.env.mock {
        return Ok(vec![Source {
            id: MOCK_INPUT.into(),
            description: "Mock line-in".into(),
        }]);
    }
    pactl::inputs().await.map_err(Error::internal)
}

fn valid(name: &str, server: Option<&str>) -> Result<(String, Option<String>)> {
    let invalid = || {
        Error::bad_request("Enter a name and a valid Sendspin server URL or leave the URL blank.")
    };
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(invalid());
    }
    let server = match server.map(str::trim).filter(|server| !server.is_empty()) {
        Some(server) if server.contains('@') => return Err(invalid()),
        Some(server) => Some(discovery::server_url(server).map_err(|_| invalid())?),
        None => None,
    };
    Ok((name.into(), server))
}

fn is_taken(entries: &[LineInConfig], new: &LineInConfig) -> bool {
    entries.iter().any(|entry| {
        entry.device == new.device || entry.name.to_lowercase() == new.name.to_lowercase()
    })
}

fn launch(app: &Arc<App>, entry: LineInConfig) -> Running {
    let status = Status::new(Mutex::new(CONNECTING));
    let (app, shown) = (app.clone(), status.clone());
    let task = Task::spawn(move |stop| run(app, entry, shown, stop));
    Running { status, task }
}

async fn run(
    app: Arc<App>,
    entry: LineInConfig,
    status: Status,
    mut stop: oneshot::Receiver<StopReason>,
) {
    let mut pause = FIRST_PAUSE;
    let mut last = String::new();
    while let Err(Failure(shown, details)) = session(&app, &entry, &status, &mut stop).await {
        *status.lock() = shown;
        if details != last {
            tracing::warn!("Line-in '{}': {shown}: {details}", entry.name);
            last = details;
        }
        // The other failures end a connection that worked, or wait for the input to come back.
        let next = if shown == NO_CONNECTION {
            (pause * 2).min(MAX_PAUSE)
        } else {
            pause = FIRST_PAUSE;
            FIRST_PAUSE
        };
        tokio::select! {
            () = tokio::time::sleep(pause) => pause = next,
            _ = &mut stop => return,
        }
    }
}

/// One connection. Returns without a failure when the user or the end of the program stops it.
async fn session(
    app: &App,
    entry: &LineInConfig,
    status: &Status,
    stop: &mut oneshot::Receiver<StopReason>,
) -> std::result::Result<(), Failure> {
    require_input(app, entry).await?;
    if *status.lock() != NO_CONNECTION {
        *status.lock() = CONNECTING;
    }
    let builder = ProtocolClientBuilder::builder()
        .persistence(Arc::new(FileStore::new(player::identity_dir(
            app,
            &entry.identity_id,
        ))))
        // There is no pairing in the library yet. The user allows the input in Music Assistant.
        .unpaired_access(true)
        .name(entry.name.clone())
        .product_name(Some("MultiSendSpin".to_string()))
        .software_version(Some(env!("CARGO_PKG_VERSION").to_string()))
        .source(SourceState {
            // shortcut: no level detection, so Music Assistant cannot start by itself when a
            // record begins. Upgrade when somebody wants that; it means recording all the time.
            signal: Signal::Present,
            supported_commands: None,
            name: None,
        })
        .build();
    let connect = async {
        let servers = match &entry.server {
            Some(server) => vec![server.clone()],
            None => app.discovery.servers().await,
        };
        session::connect_any(&builder, &servers).await
    };
    let (client, server) = tokio::select! {
        connected = connect => connected.map_err(|error| Failure(NO_CONNECTION, error.to_string()))?,
        _ = &mut *stop => return Ok(()),
    };
    tracing::info!("Line-in '{}' connected to {server}", entry.name);

    let mut conn = client.split();
    let may_record = |activation: &ServerActivate| {
        activation.is_active(ROLE) && activation.activities.contains(&Activity::Playback)
    };
    let mut allowed = conn.activation.is_active(ROLE);
    let mut capture: Option<Capture> = None;
    let mut check = tokio::time::interval(CHECK_INTERVAL);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_answer = Instant::now();
    let lost = |error: sendspin::error::Error| Failure(DISCONNECTED, error.to_string());

    let result = loop {
        *status.lock() = match (&capture, allowed) {
            (Some(_), _) => STREAMING,
            (None, true) => READY,
            (None, false) => NOT_ALLOWED,
        };
        let step = tokio::select! {
            message = conn.messages.recv() => match message {
                None => Err(Failure(DISCONNECTED, "the server closed the connection".into())),
                Some(Message::ServerActivate(activation)) => {
                    allowed = activation.is_active(ROLE);
                    if !may_record(&activation) && capture.take().is_some() {
                        conn.sender.end_source().await.map_err(lost)
                    } else {
                        Ok(())
                    }
                }
                Some(Message::ServerCommand(command)) => match command.source.map(|s| s.command) {
                    Some(SourceCommandType::Start) => {
                        // Every start gets a stream of its own.
                        drop(capture.take());
                        match open(app, entry).await {
                            Ok(opened) => {
                                capture = Some(opened);
                                conn.sender.start_source(format()).await.map_err(lost)
                            }
                            Err(error) => Err(Failure(NO_AUDIO, error)),
                        }
                    }
                    Some(SourceCommandType::Stop) if capture.take().is_some() => {
                        conn.sender.end_source().await.map_err(lost)
                    }
                    _ => Ok(()),
                },
                Some(_) => Ok(()),
            },
            chunk = async { capture.as_mut().expect("checked").next().await }, if capture.is_some() => {
                match chunk {
                    Ok(chunk) => {
                        let captured = {
                            let clock = conn.clock_sync.lock();
                            clock.client_to_server_micros(clock.instant_to_client_micros(chunk.captured))
                        };
                        match captured {
                            Some(at) => match timeout(SEND_TIMEOUT, conn.sender.send_source_audio(at, &chunk.pcm)).await {
                                Ok(sent) => sent.map_err(lost),
                                Err(_) => Err(Failure(DISCONNECTED, "the server takes no audio".into())),
                            },
                            None => Ok(()),
                        }
                    }
                    Err(error) => Err(Failure(NO_AUDIO, error)),
                }
            }
            _ = check.tick() => {
                if !conn.clock_sync.lock().is_stale() {
                    last_answer = Instant::now();
                }
                if last_answer.elapsed() > session::FROZEN_AFTER {
                    Err(Failure(DISCONNECTED, "the server does not answer".into()))
                } else {
                    require_input(app, entry).await
                }
            }
            reason = &mut *stop => break Ok(reason.unwrap_or(StopReason::Shutdown)),
        };
        if let Err(failure) = step {
            break Err(failure);
        }
    };
    drop(capture);
    let goodbye = match result {
        Ok(StopReason::User) => GoodbyeReason::UserRequest,
        Ok(StopReason::Shutdown) => GoodbyeReason::Shutdown,
        Ok(StopReason::Restart) | Err(_) => GoodbyeReason::Restart,
    };
    let _ = timeout(Duration::from_secs(2), conn.guard.disconnect(goodbye)).await;
    result.map(|_| ())
}

async fn require_input(app: &App, entry: &LineInConfig) -> std::result::Result<(), Failure> {
    let unavailable = |details| Failure(NO_INPUT, details);
    let inputs = inputs(app)
        .await
        .map_err(|error| unavailable(error.message))?;
    if inputs.iter().any(|input| input.id == entry.device) {
        Ok(())
    } else {
        Err(unavailable(format!("{} not found", entry.device)))
    }
}

async fn open(app: &App, entry: &LineInConfig) -> std::result::Result<Capture, String> {
    if app.env.mock {
        Ok(Capture::simulated())
    } else {
        Capture::open(&entry.device).await
    }
}

fn format() -> SourceFormat {
    SourceFormat {
        codec: "pcm".into(),
        channels: CHANNELS,
        sample_rate: RATE,
        bit_depth: BIT_DEPTH,
        codec_header: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, device: &str) -> LineInConfig {
        LineInConfig {
            name: name.into(),
            device: device.into(),
            ..LineInConfig::default()
        }
    }

    #[test]
    fn only_clean_names_and_websocket_addresses_are_accepted() {
        let (name, server) = valid(" Vinyl ", Some("wss://ma:8927")).unwrap();
        assert_eq!(name, "Vinyl");
        assert_eq!(server.as_deref(), Some("wss://ma:8927/sendspin"));
        assert_eq!(valid("Vinyl", Some(" ")).unwrap().1, None);
        assert!(valid(&"ü".repeat(64), None).is_ok());
        for name in ["", " ", "a\nb", &"x".repeat(65)] {
            assert!(valid(name, None).is_err(), "{name:?}");
        }
        for server in ["ma", "http://ma", "ws://me:secret@ma/sendspin"] {
            assert!(valid("Vinyl", Some(server)).is_err(), "{server}");
        }
    }

    #[test]
    fn name_and_input_are_used_once() {
        let known = [entry("Vinyl", "usb"), entry("Übung", "hdmi")];
        assert!(is_taken(&known, &entry("Tape", "usb")));
        assert!(is_taken(&known, &entry("übung", "spdif")));
        assert!(!is_taken(&known, &entry("Tape", "spdif")));
    }
}
