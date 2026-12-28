//! Audio inputs that Music Assistant can listen to.
//!
//! Each one is a Sendspin client of its own with the source role. It records only while the
//! server asks for it, and only after the user allowed the input in Music Assistant.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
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
use crate::audio::capture::{Capture, Level, BIT_DEPTH, CHANNELS, RATE};
use crate::audio::pactl::{self, Source};
use crate::config::{self, IdentifiersConfig, LineInConfig, YamlFile};
use crate::devices;
use crate::discovery;
use crate::error::{Error, Result};
use crate::player::{self, session, StopReason, Task};

const ROLE: &str = "source@v1";
const MOCK_INPUT: &str = "mock.line-in";
const CHECK_INTERVAL: Duration = Duration::from_secs(5);
const FIRST_PAUSE: Duration = Duration::from_secs(5);
const MAX_PAUSE: Duration = Duration::from_secs(60);
/// How many chunks tell whether music plays already before the connection. One second.
const FIRST_CHUNKS: u32 = 50;
/// A server that takes this long to accept 20 ms of audio is gone.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

const CONNECTING: &str = "Connecting";
const NOT_ALLOWED: &str = "Allow in Music Assistant";
const READY: &str = "Ready";
const WAITING: &str = "Ready - waiting for a signal";
const STREAMING: &str = "Streaming";
const NO_RECORDING: &str = "Capture failed";
const UNKNOWN_SERVER: &str = "Unknown server";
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

/// What an input can be changed to. Missing values stay as they are.
#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Change {
    pub device: Option<String>,
    pub auto_start: Option<bool>,
    pub server_id: Option<String>,
    /// Older clients send this when asking to change the server pin.
    pub trust_server: bool,
}

impl LineIns {
    pub fn new(dir: &std::path::Path) -> Self {
        let saved = YamlFile::<Vec<LineInConfig>>::load_private(dir, "line-ins.yaml");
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
            // The web UI can add inputs while the program still starts.
            if running.contains_key(&entry.identity_id) {
                continue;
            }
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
                let status = status.map_or(CONNECTING, |line_in| *line_in.status.lock());
                json!({
                    "id": entry.identity_id,
                    "name": entry.name,
                    "device": entry.device,
                    "status": status,
                    "autoStart": entry.auto_start,
                    "unknownServer": status == UNKNOWN_SERVER,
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
        server_id: &str,
        auto_start: bool,
    ) -> Result<()> {
        let (name, server) = valid(name, server)?;
        let server_id = server_key(server_id)?;
        let input = &input(app, device).await?;
        let entry = LineInConfig {
            identity_id: config::new_id(),
            name,
            device: device.into(),
            identifiers: identity(input),
            server,
            server_id: Some(server_id),
            auto_start,
        };
        let mut running = self.running.lock().await;
        if self
            .saved
            .read(|entries| is_taken(entries, &entry.name, input))
        {
            return Err(Error::conflict("That name or input is already in use."));
        }
        self.saved.update(|entries| entries.push(entry.clone()))?;
        tracing::info!("Line-in '{}' added for {}", entry.name, entry.device);
        running.insert(entry.identity_id.clone(), launch(app, entry));
        Ok(())
    }

    /// Keeps the identity, so Music Assistant does not have to allow the input again.
    pub async fn change(&self, app: &Arc<App>, id: &str, change: Change) -> Result<()> {
        // A legacy trust request still needs an explicit key.
        let server_id = change
            .server_id
            .as_deref()
            .or(change.trust_server.then_some(""))
            .map(server_key)
            .transpose()?;
        let input = match &change.device {
            Some(device) => Some(input(app, device).await),
            None => None,
        };
        let mut running = self.running.lock().await;
        let mut others = self.saved.read(Clone::clone);
        let index = others.iter().position(|entry| entry.identity_id == id);
        let index = index.ok_or_else(|| Error::not_found("Line-in not found"))?;
        let name = others.remove(index).name;
        let input = input.transpose()?;
        if input
            .as_ref()
            .is_some_and(|input| is_taken(&others, &name, input))
        {
            return Err(Error::conflict("That input is already in use."));
        }
        // It writes what it finds out into the same settings, so it has to end first.
        if let Some(line_in) = running.remove(id) {
            line_in.task.end(StopReason::Restart).await;
        }
        let saved = self.saved.update(|entries| {
            let entry = &mut entries[index];
            if let Some(input) = input {
                entry.identifiers = identity(&input);
                entry.device = input.id;
            }
            entry.auto_start = change.auto_start.unwrap_or(entry.auto_start);
            if let Some(server_id) = server_id {
                entry.server_id = Some(server_id);
            }
        });
        let entry = self.saved.read(|entries| entries[index].clone());
        tracing::info!("Line-in '{name}' changed");
        running.insert(id.into(), launch(app, entry));
        saved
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
            identifiers: None,
        }]);
    }
    pactl::inputs().await.map_err(Error::internal)
}

async fn input(app: &App, device: &str) -> Result<Source> {
    let mut inputs = inputs(app).await?.into_iter();
    inputs
        .find(|input| input.id == device)
        .ok_or_else(|| Error::bad_request("Input unavailable. Refresh the input list."))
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

fn is_taken(entries: &[LineInConfig], name: &str, input: &Source) -> bool {
    entries
        .iter()
        .any(|entry| is_input(entry, input) || entry.name.to_lowercase() == name.to_lowercase())
}

fn server_key(text: &str) -> Result<String> {
    let text = text.trim();
    if text.len() == 43
        && BASE64_URL_SAFE_NO_PAD
            .decode(text)
            .is_ok_and(|key| key.len() == 32)
    {
        Ok(text.into())
    } else {
        Err(Error::bad_request("Enter the Sendspin server public key."))
    }
}

/// The present input that belongs to a saved one.
fn find<'a>(entry: &LineInConfig, inputs: &'a [Source]) -> std::result::Result<&'a Source, String> {
    let mut found = inputs.iter().filter(|input| is_input(entry, input));
    match (found.next(), found.next()) {
        (Some(input), None) => Ok(input),
        (None, _) => Err(format!("{} not found", entry.device)),
        _ => Err(format!("{} exists more than once", entry.device)),
    }
}

/// The name alone is not enough. It can hold the number of the sound card, which another card can
/// have after a restart, and that may be a microphone.
fn is_input(entry: &LineInConfig, input: &Source) -> bool {
    if entry.identifiers.is_none() {
        return entry.device == input.id;
    }
    entry.identifiers == identity(input) && profile(&entry.device) == profile(&input.id)
}

/// The sound card and where it is plugged in. Cheap cards share serial numbers, so a card in
/// another USB port counts as another one. None if there is no such place.
fn identity(input: &Source) -> Option<IdentifiersConfig> {
    let ids = input.identifiers.clone()?;
    let port = devices::port(ids.bus_path.as_ref()).map(String::from);
    let place = port.or(ids.bus_path);
    (place.is_some() || ids.bluetooth_mac.is_some()).then_some(IdentifiersConfig {
        serial: ids.serial,
        bus_path: place,
        vendor_id: ids.vendor_id,
        product_id: ids.product_id,
        bluetooth_mac: ids.bluetooth_mac,
        ..IdentifiersConfig::default()
    })
}

/// Tells the inputs of one card apart. PulseAudio appends a number to names that exist already.
fn profile(name: &str) -> Option<&str> {
    let mut parts = name.rsplit('.');
    parts.find(|part| part.parse::<u32>().is_err())
}

fn launch(app: &Arc<App>, entry: LineInConfig) -> Running {
    let status = Status::new(Mutex::new(CONNECTING));
    let (app, shown) = (app.clone(), status.clone());
    let task = Task::spawn(move |stop| run(app, entry, shown, stop));
    Running { status, task }
}

async fn run(
    app: Arc<App>,
    mut entry: LineInConfig,
    status: Status,
    mut stop: oneshot::Receiver<StopReason>,
) {
    let mut pause = FIRST_PAUSE;
    let mut last = String::new();
    while let Err(Failure(shown, details)) = session(&app, &mut entry, &status, &mut stop).await {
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
    entry: &mut LineInConfig,
    status: &Status,
    stop: &mut oneshot::Receiver<StopReason>,
) -> std::result::Result<(), Failure> {
    let Some(server_id) = entry.server_id.clone() else {
        return Err(Failure(
            UNKNOWN_SERVER,
            "Enter the Sendspin server public key.".into(),
        ));
    };
    require_input(app, entry).await?;
    if *status.lock() != NO_CONNECTION {
        *status.lock() = CONNECTING;
    }
    // With automatic start it records all the time, otherwise only while the server wants it.
    let mut capture: Option<Capture> = None;
    let mut level = Level::default();
    let mut playing = true;
    if entry.auto_start {
        // The server starts only when the signal changes, so music that plays already must be
        // reported as such from the beginning. Otherwise it would start again after every break.
        let listen = async {
            let opened = capture.insert(open(app, entry).await?);
            for _ in 0..FIRST_CHUNKS {
                let chunk = opened.next().await;
                let chunk = chunk.map_err(|error| Failure(NO_AUDIO, error))?;
                playing = level.hear(&chunk.pcm);
            }
            Ok(())
        };
        tokio::select! {
            heard = listen => heard?,
            _ = &mut *stop => return Ok(()),
        }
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
            signal: signal(playing),
            supported_commands: None,
            name: None,
        })
        .build();
    let connect = async {
        let servers = match &entry.server {
            Some(server) => vec![server.clone()],
            None => app.discovery.servers().await,
        };
        session::connect_any(&builder, &servers, |key| server_id == key).await
    };
    let client = tokio::select! {
        connected = connect => connected,
        _ = &mut *stop => return Ok(()),
    };
    let (client, server) = client.map_err(|error| {
        let shown = if error.unknown_server {
            UNKNOWN_SERVER
        } else {
            NO_CONNECTION
        };
        Failure(shown, error.details)
    })?;
    tracing::info!("Line-in '{}' connected to {server}", entry.name);

    let mut conn = client.split();
    let may_record = |activation: &ServerActivate| {
        activation.is_active(ROLE) && activation.activities.contains(&Activity::Playback)
    };
    let mut allowed = conn.activation.is_active(ROLE);
    let mut streaming = false;
    // The server wanted a recording that did not work.
    let mut failed = false;
    let mut check = tokio::time::interval(CHECK_INTERVAL);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_answer = Instant::now();
    let lost = |error: sendspin::error::Error| Failure(DISCONNECTED, error.to_string());

    let result = loop {
        *status.lock() = match (streaming, allowed) {
            (true, _) => STREAMING,
            (false, false) => NOT_ALLOWED,
            (false, true) if failed => NO_RECORDING,
            (false, true) if !playing => WAITING,
            (false, true) => READY,
        };
        let step = tokio::select! {
            // Audio comes last, so that nothing is sent after the end was asked for.
            biased;
            reason = &mut *stop => break Ok(reason.unwrap_or(StopReason::Shutdown)),
            message = conn.messages.recv() => match message {
                None => Err(Failure(DISCONNECTED, "the server closed the connection".into())),
                Some(Message::ServerActivate(activation)) => {
                    allowed = activation.is_active(ROLE);
                    if !may_record(&activation) && std::mem::take(&mut streaming) {
                        capture = capture.filter(|_| entry.auto_start);
                        conn.sender.end_source().await.map_err(lost)
                    } else {
                        Ok(())
                    }
                }
                Some(Message::ServerCommand(command)) => match command.source.map(|s| s.command) {
                    // The specification wants a start ignored while the stream is open.
                    Some(SourceCommandType::Start) if !streaming => {
                        let opened = match capture.take() {
                            Some(running) => Ok(running),
                            None => open(app, entry).await,
                        };
                        failed = matches!(&opened, Err(Failure(NO_AUDIO, _)));
                        match opened {
                            Ok(opened) => {
                                capture = Some(opened);
                                streaming = true;
                                conn.sender.start_source(format()).await.map_err(lost)
                            }
                            Err(Failure(_, details)) if failed => {
                                tracing::warn!("Line-in '{}': {NO_RECORDING}: {details}", entry.name);
                                conn.sender.end_source().await.map_err(lost)
                            }
                            Err(failure) => Err(failure),
                        }
                    }
                    Some(SourceCommandType::Stop) => {
                        failed = false;
                        capture = capture.filter(|_| entry.auto_start);
                        if std::mem::take(&mut streaming) {
                            conn.sender.end_source().await.map_err(lost)
                        } else {
                            Ok(())
                        }
                    }
                    _ => Ok(()),
                },
                Some(_) => Ok(()),
            },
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
            chunk = async { capture.as_mut().expect("checked").next().await }, if capture.is_some() => {
                let before = playing;
                if let (true, Ok(chunk)) = (entry.auto_start, &chunk) {
                    playing = level.hear(&chunk.pcm);
                }
                if playing != before {
                    if let Err(error) = conn.sender.set_source_signal(signal(playing)).await {
                        break Err(lost(error));
                    }
                }
                match chunk {
                    Ok(_) if !streaming => Ok(()),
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

/// Checks that the input is there and follows it to its present name.
async fn require_input(app: &App, entry: &mut LineInConfig) -> std::result::Result<(), Failure> {
    let unavailable = |details| Failure(NO_INPUT, details);
    let inputs = inputs(app)
        .await
        .map_err(|error| unavailable(error.message))?;
    let input = find(entry, &inputs).map_err(unavailable)?;
    let identifiers = identity(input);
    if input.id != entry.device || identifiers != entry.identifiers {
        (entry.device, entry.identifiers) = (input.id.clone(), identifiers);
        tracing::info!("Line-in '{}' uses {}", entry.name, entry.device);
        remember(app, entry);
    }
    Ok(())
}

/// Saves what the running input found out. Nobody else changes its settings meanwhile.
fn remember(app: &App, entry: &LineInConfig) {
    let saved = app.line_ins.saved.update(|entries| {
        for saved in entries.iter_mut() {
            if saved.identity_id == entry.identity_id {
                saved.clone_from(entry);
            }
        }
    });
    if let Err(error) = saved {
        tracing::error!("{error}");
    }
}

fn signal(playing: bool) -> Signal {
    if playing {
        Signal::Present
    } else {
        Signal::Absent
    }
}

async fn open(app: &App, entry: &mut LineInConfig) -> std::result::Result<Capture, Failure> {
    require_input(app, entry).await?;
    if app.env.mock {
        return Ok(Capture::simulated());
    }
    let capture = Capture::open(&entry.device).await;
    capture.map_err(|error| Failure(NO_AUDIO, error))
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
pub(crate) mod tests {
    use super::*;
    use crate::devices::Identifiers;

    const SERVER_KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";

    pub(crate) fn mock_app() -> (std::path::PathBuf, Arc<App>) {
        let dir = std::env::temp_dir().join(format!("mss-line-in-{}", config::new_id()));
        let env = crate::env::Env {
            haos: false,
            mock: true,
            reset_sinks: false,
            config_dir: dir.clone(),
            web_root: dir.clone(),
            port: 0,
            password: None,
            proxy: Ok(None),
            mqtt_tls: true,
            log_level: "info",
            version: String::new(),
            build: String::new(),
        };
        (dir, Arc::new(App::new(env, Arc::default())))
    }

    #[tokio::test]
    async fn a_line_in_cannot_start_without_an_explicit_server_key() {
        let (dir, app) = mock_app();
        let lines = &app.line_ins;
        let error = lines
            .add(&app, "Vinyl", MOCK_INPUT, None, "", true)
            .await
            .unwrap_err();
        assert_eq!(error.status.as_u16(), 400);
        assert!(lines.saved.read(Vec::is_empty));

        let mut restored = entry("Vinyl", MOCK_INPUT);
        restored.auto_start = true;
        let status = Status::new(Mutex::new(CONNECTING));
        let (_stop, mut shutdown) = oneshot::channel();
        let result = session(&app, &mut restored, &status, &mut shutdown).await;
        assert!(matches!(result, Err(Failure(UNKNOWN_SERVER, _))));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn legacy_trust_requests_never_clear_the_pinned_server_key() {
        let (dir, app) = mock_app();
        let lines = &app.line_ins;
        lines
            .add(&app, "Vinyl", MOCK_INPUT, None, SERVER_KEY, false)
            .await
            .unwrap();
        let saved = || lines.saved.read(|entries| entries[0].clone());
        let id = saved().identity_id;
        let legacy =
            serde_json::from_value(json!({"trustServer": true, "autoStart": true})).unwrap();
        let error = lines.change(&app, &id, legacy).await.unwrap_err();
        assert_eq!(error.status.as_u16(), 400);
        assert_eq!(error.message, "Enter the Sendspin server public key.");
        assert_eq!(saved().server_id.as_deref(), Some(SERVER_KEY));
        assert!(!saved().auto_start);

        let ordinary =
            serde_json::from_value(json!({"trustServer": false, "autoStart": true})).unwrap();
        lines.change(&app, &id, ordinary).await.unwrap();
        assert!(saved().auto_start);
        assert_eq!(saved().server_id.as_deref(), Some(SERVER_KEY));

        let key = BASE64_URL_SAFE_NO_PAD.encode([2; 32]);
        let explicit =
            serde_json::from_value(json!({"trustServer": true, "serverId": key})).unwrap();
        lines.change(&app, &id, explicit).await.unwrap();
        assert_eq!(saved().server_id.as_deref(), Some(key.as_str()));
        lines.stop().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn an_input_added_during_the_start_runs_once() {
        let (dir, app) = mock_app();
        let lines = &app.line_ins;
        lines
            .add(&app, "Vinyl", MOCK_INPUT, None, SERVER_KEY, false)
            .await
            .unwrap();
        let status = || async {
            let running = lines.running.lock().await;
            running.values().next().unwrap().status.clone()
        };
        let before = status().await;
        lines.start(&app).await;
        assert!(Arc::ptr_eq(&before, &status().await));
        lines.stop().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_change_keeps_the_identity() {
        let (dir, app) = mock_app();
        let lines = &app.line_ins;
        lines
            .add(&app, "Vinyl", MOCK_INPUT, None, SERVER_KEY, false)
            .await
            .unwrap();
        let first = || lines.saved.read(|entries| entries[0].clone());
        let id = first().identity_id;
        let pin = |entries: &mut Vec<LineInConfig>| {
            entries[0].server_id = Some("old".into());
            entries.push(LineInConfig {
                identity_id: config::new_id(),
                ..entry("Tape", "gone")
            });
        };
        lines.saved.update(pin).unwrap();
        lines.start(&app).await;

        let to = |device: &str| Change {
            device: Some(device.into()),
            ..Change::default()
        };
        let code = |result: Result<()>| result.unwrap_err().status.as_u16();
        assert_eq!(code(lines.change(&app, "none", to(MOCK_INPUT)).await), 404);
        assert_eq!(code(lines.change(&app, &id, to("none")).await), 400);
        let tape = lines.saved.read(|entries| entries[1].identity_id.clone());
        assert_eq!(code(lines.change(&app, &tape, to(MOCK_INPUT)).await), 409);

        // Its own input is not taken.
        let change = Change {
            auto_start: Some(true),
            ..to(MOCK_INPUT)
        };
        lines.change(&app, &id, change).await.unwrap();
        assert_eq!(
            (first().identity_id, first().auto_start),
            (id.clone(), true)
        );
        assert_eq!(first().server_id.as_deref(), Some("old"));
        let view = &lines.views().await[0];
        assert_eq!(
            (&view["autoStart"], &view["unknownServer"]),
            (&json!(true), &json!(false))
        );
        let trust = Change {
            server_id: Some(SERVER_KEY.into()),
            ..Change::default()
        };
        lines.change(&app, &id, trust).await.unwrap();
        assert_eq!(
            (first().server_id.as_deref(), first().auto_start),
            (Some(SERVER_KEY), true)
        );
        assert_eq!(lines.running.lock().await.len(), 2);
        lines.stop().await;
        std::fs::remove_dir_all(dir).unwrap();
    }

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

    /// An input the way Docker names it, with the number of the card.
    fn input(card: u8, profile: &str, port: &str) -> Source {
        Source {
            id: format!("alsa_input.alsa_card_{card}.{profile}"),
            description: String::new(),
            identifiers: Some(Identifiers {
                // Cheap cards of one kind all have the same.
                serial: Some("0001".into()),
                bus_path: Some(format!("/devices/usb1/{port}/{port}:1.0/sound/card{card}")),
                ..Identifiers::default()
            }),
        }
    }

    fn saved(input: &Source) -> LineInConfig {
        LineInConfig {
            identifiers: identity(input),
            ..entry("Vinyl", &input.id)
        }
    }

    fn found(entry: &LineInConfig, inputs: &[Source]) -> Option<String> {
        find(entry, inputs).ok().map(|input| input.id.clone())
    }

    #[test]
    fn another_card_with_the_same_name_is_not_recorded() {
        let vinyl = saved(&input(2, "analog-stereo", "1-3"));
        let microphone = input(2, "analog-stereo", "1-4");
        assert_eq!(found(&vinyl, std::slice::from_ref(&microphone)), None);
        // Both cards are there, with swapped numbers.
        let turned = input(3, "analog-stereo", "1-3");
        assert_eq!(
            found(&vinyl, &[microphone, turned.clone()]),
            Some(turned.id)
        );
    }

    #[test]
    fn a_card_is_found_under_its_new_number() {
        let vinyl = saved(&input(2, "analog-stereo", "1-3"));
        let digital = input(5, "iec958-stereo", "1-3");
        let analog = input(5, "analog-stereo", "1-3");
        assert_eq!(
            found(&vinyl, &[digital.clone(), analog.clone()]),
            Some(analog.id)
        );
        assert_eq!(found(&vinyl, &[digital]), None);
    }

    #[test]
    fn names_with_a_counter_belong_to_the_same_card() {
        // PulseAudio on Home Assistant counts cards of the same kind like this.
        let named = |id: &str, port: &str| Source {
            id: id.into(),
            description: String::new(),
            identifiers: Some(Identifiers {
                bus_path: Some(port.into()),
                ..Identifiers::default()
            }),
        };
        let vinyl = saved(&named("alsa_input.usb-C.analog-stereo", "usb-0:3:1.0"));
        let inputs = [
            named("alsa_input.usb-C.analog-stereo", "usb-0:4:1.0"),
            named("alsa_input.usb-C.analog-stereo.2", "usb-0:3:1.0"),
        ];
        assert_eq!(found(&vinyl, &inputs), Some(inputs[1].id.clone()));
        // Nobody can tell which one it is.
        let twice = [inputs[1].clone(), inputs[1].clone()];
        assert_eq!(found(&vinyl, &twice), None);
    }

    #[test]
    fn entries_of_the_old_version_are_found_by_name() {
        let card = input(2, "analog-stereo", "1-3");
        let old = entry("Vinyl", &card.id);
        assert_eq!(found(&old, std::slice::from_ref(&card)), Some(card.id));
        // An input without a sound card has nothing else.
        let pipe = Source {
            id: "pipe".into(),
            description: String::new(),
            identifiers: None,
        };
        assert_eq!(
            found(&saved(&pipe), std::slice::from_ref(&pipe)),
            Some(pipe.id)
        );
    }

    #[test]
    fn name_and_input_are_used_once() {
        let card = input(2, "analog-stereo", "1-3");
        let known = [saved(&card), entry("Übung", "hdmi")];
        assert!(is_taken(&known, "Tape", &card));
        assert!(is_taken(&known, "Tape", &input(4, "analog-stereo", "1-3")));
        let free = input(2, "analog-stereo", "1-4");
        assert!(is_taken(&known, "übung", &free));
        assert!(!is_taken(&known, "Tape", &free));
    }
}
