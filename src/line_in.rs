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
        let Some(input) = inputs.iter().find(|input| input.id == device) else {
            return Err(Error::bad_request(
                "Input unavailable. Refresh the input list.",
            ));
        };
        let entry = LineInConfig {
            identity_id: config::new_id(),
            name,
            device: device.into(),
            identifiers: identity(input),
            server,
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
                            Err(failure) => Err(failure),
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
    Ok(())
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
mod tests {
    use super::*;
    use crate::devices::Identifiers;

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
