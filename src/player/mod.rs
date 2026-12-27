//! The configured players and the task that keeps each of them connected.

pub mod session;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use sendspin::audio::ControlUpdate;
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch, Notify};
use tokio::task::JoinHandle;

use crate::app::App;
use crate::audio::formats;
use crate::config::PlayerConfig;
use crate::error::{Error, Result};
use session::{End, Job};

const MAX_RETRY_PAUSE: Duration = Duration::from_secs(30);
/// How long a player may take to say goodbye to the server.
const STOP_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Starting,
    Connected,
    Playing,
    Stopped,
    Reconnecting,
    WaitingForServer,
    WaitingForDevice,
}

/// What the user and the server can change while a player runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Controls {
    pub volume: u8,
    pub muted: bool,
    pub delay_ms: u16,
}

impl Controls {
    fn with(self, update: ControlUpdate) -> Self {
        Self {
            volume: update.volume.unwrap_or(self.volume),
            muted: update.muted.unwrap_or(self.muted),
            delay_ms: update.output_delay_ms.unwrap_or(self.delay_ms),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum StopReason {
    User,
    Restart,
    Shutdown,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub artwork_url: Option<String>,
    pub duration_ms: Option<i64>,
    pub position_ms: Option<i64>,
}

#[derive(Clone)]
struct Status {
    state: State,
    server_name: Option<String>,
    address: Option<String>,
    created_at: String,
    connected_at: Option<String>,
    error: Option<String>,
    attempts: Option<u32>,
    next_attempt: Option<String>,
    track: Option<Track>,
    /// Codec, sample rate and bit depth of the current stream.
    stream: Option<(String, u32, Option<u8>)>,
    stats: Stats,
}

/// Refreshed every second while connected.
#[derive(Clone, Copy, Default)]
struct Stats {
    clock_synced: bool,
    clock_offset_ms: f64,
    clock_uncertainty_ms: f64,
    clock_drift_ppm: f64,
    clock_drift_used: bool,
    clock_samples: u32,
    rendering: bool,
    sync_error_us: i64,
    queued_ms: u64,
    underruns: u64,
    frames_received: u64,
    frames_rendered: u64,
    frames_inserted: u64,
    frames_dropped: u64,
}

pub struct Player {
    name: Mutex<String>,
    controls: watch::Sender<Controls>,
    /// Local requests that have yet to reach the output. Also serializes delay persistence.
    pending_controls: Mutex<ControlUpdate>,
    status: Mutex<Status>,
    task: Mutex<Option<Task>>,
    changed: Arc<Notify>,
}

/// A connection to the server that runs in the background.
pub struct Task {
    stop: oneshot::Sender<StopReason>,
    handle: JoinHandle<()>,
}

impl Task {
    pub fn spawn<F: Future<Output = ()> + Send + 'static>(
        run: impl FnOnce(oneshot::Receiver<StopReason>) -> F,
    ) -> Self {
        let (stop, stopped) = oneshot::channel();
        let handle = tokio::spawn(run(stopped));
        Self { stop, handle }
    }

    /// Waits for the end, so that no second task uses the same identity.
    pub async fn end(self, reason: StopReason) {
        let Self { stop, mut handle } = self;
        let _ = stop.send(reason);
        if tokio::time::timeout(STOP_TIMEOUT, &mut handle)
            .await
            .is_err()
        {
            // Without a limit, a task stuck in PulseAudio would also block all others.
            handle.abort();
            let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
        }
    }
}

impl Player {
    fn new(name: &str, config: &PlayerConfig, changed: Arc<Notify>) -> Self {
        Self {
            name: Mutex::new(name.into()),
            controls: watch::channel(Self::start_controls(config)).0,
            pending_controls: Mutex::default(),
            status: Mutex::new(Status::new(State::Stopped)),
            task: Mutex::new(None),
            changed,
        }
    }

    fn start_controls(config: &PlayerConfig) -> Controls {
        Controls {
            volume: config.volume(),
            muted: false,
            delay_ms: config.delay(),
        }
    }

    fn name(&self) -> String {
        self.name.lock().clone()
    }

    fn request_controls(&self, app: &App, update: ControlUpdate) -> Result<()> {
        let mut pending = self.pending_controls.lock();
        if let Some(delay) = update.output_delay_ms {
            self.save_delay(app, delay)?;
        }
        self.queue_controls(&mut pending, update);
        Ok(())
    }

    fn queue_controls(&self, pending: &mut ControlUpdate, update: ControlUpdate) {
        pending.volume = update.volume.or(pending.volume);
        pending.muted = update.muted.or(pending.muted);
        pending.output_delay_ms = update.output_delay_ms.or(pending.output_delay_ms);
        self.controls
            .send_modify(|current| *current = current.with(update));
        self.changed.notify_one();
    }

    fn save_delay(&self, app: &App, delay: u16) -> Result<()> {
        let name = self.name();
        app.saved_players
            .update(|players| {
                players
                    .get_mut(&name)
                    .map(|config| config.output_delay_ms = Some(delay.into()))
            })?
            .ok_or_else(|| Error::not_found(format!("Player '{name}' not found")))
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock());
        self.changed.notify_one();
    }

    fn set_state(&self, state: State, error: Option<String>) {
        self.update(|status| {
            status.state = state;
            status.error = error;
        });
    }
}

impl Status {
    fn new(state: State) -> Self {
        Self {
            state,
            server_name: None,
            address: None,
            created_at: now(),
            connected_at: None,
            error: None,
            attempts: None,
            next_attempt: None,
            track: None,
            stream: None,
            stats: Stats::default(),
        }
    }
}

fn now() -> String {
    jiff::Timestamp::now().to_string()
}

#[derive(Default)]
pub struct Players {
    /// Every configured player, also stopped ones.
    list: Mutex<BTreeMap<String, Arc<Player>>>,
    /// Creating, starting, stopping, renaming and deleting happen one after the other.
    one_at_a_time: tokio::sync::Mutex<()>,
    changed: Arc<Notify>,
}

/// The settings for a new player.
pub struct NewPlayer {
    pub name: String,
    pub device: String,
    pub server: Option<String>,
    pub volume: i32,
    pub delay_ms: i32,
    pub advertised_format: Option<String>,
    pub buffer_size_ms: i32,
}

impl Players {
    pub fn changed(&self) {
        self.changed.notify_one();
    }

    fn get(&self, name: &str) -> Result<Arc<Player>> {
        self.list
            .lock()
            .get(name)
            .cloned()
            .ok_or_else(|| Error::not_found(format!("Player '{name}' not found")))
    }

    pub async fn autostart(&self, app: &Arc<App>) {
        let _guard = self.one_at_a_time.lock().await;
        for (name, config) in app.saved_players.read(Clone::clone) {
            let player = Arc::new(Player::new(&name, &config, self.changed.clone()));
            self.list.lock().insert(name.clone(), player.clone());
            if !config.autostart {
                continue;
            }
            // The default sink can be any room, so nobody starts there unasked.
            if config.device.is_empty() {
                tracing::warn!("Player '{name}' has no audio device and is not started");
                player.set_state(State::Stopped, Some("No audio device is assigned.".into()));
                continue;
            }
            if let Err(error) = launch(app, &player) {
                tracing::error!("{error}");
            }
        }
        self.changed();
    }

    pub async fn create(
        &self,
        app: &Arc<App>,
        new: NewPlayer,
        onboarding_request_id: Option<[u32; 4]>,
    ) -> Result<Value> {
        let _guard = self.one_at_a_time.lock().await;
        let name = valid_name(&new.name)?;
        if self.list.lock().contains_key(&name) {
            if onboarding_request_id.is_some()
                && saved(app, &name)?.onboarding_request_id == onboarding_request_id
            {
                return self.view(app, &name);
            }
            return Err(Error::conflict(format!("Player '{name}' already exists")));
        }
        if !new.device.is_empty() {
            app.devices.get(&new.device)?;
        }
        let config = PlayerConfig {
            identity_id: crate::config::new_id(),
            onboarding_request_id,
            name: name.clone(),
            device: new.device,
            server: new.server,
            volume: Some(new.volume),
            output_delay_ms: Some(new.delay_ms),
            advertised_format: new.advertised_format,
            buffer_size_ms: new.buffer_size_ms,
            ..PlayerConfig::default()
        };
        app.saved_players
            .update(|players| players.insert(name.clone(), config.clone()))?;
        let player = Arc::new(Player::new(&name, &config, self.changed.clone()));
        self.list.lock().insert(name.clone(), player.clone());
        launch(app, &player)?;
        tracing::info!("Player '{name}' created");
        self.view(app, &name)
    }

    pub async fn start(&self, app: &Arc<App>, name: &str) -> Result<Value> {
        let _guard = self.one_at_a_time.lock().await;
        let player = self.get(name)?;
        let running = player
            .task
            .lock()
            .as_ref()
            .is_some_and(|task| !task.handle.is_finished());
        if !running {
            launch(app, &player)?;
        }
        self.view(app, name)
    }

    pub async fn restart(&self, app: &Arc<App>, name: &str) -> Result<Value> {
        let _guard = self.one_at_a_time.lock().await;
        let player = self.get(name)?;
        halt(&player, StopReason::Restart).await;
        launch(app, &player)?;
        self.view(app, name)
    }

    pub async fn stop(&self, name: &str) -> Result<()> {
        let _guard = self.one_at_a_time.lock().await;
        halt(&*self.get(name)?, StopReason::User).await;
        tracing::info!("Player '{name}' stopped");
        Ok(())
    }

    pub async fn stop_all(&self) {
        let _guard = self.one_at_a_time.lock().await;
        let mut stopping = tokio::task::JoinSet::new();
        let players: Vec<_> = self.list.lock().values().cloned().collect();
        for player in players {
            stopping.spawn(async move { halt(&player, StopReason::Shutdown).await });
        }
        stopping.join_all().await;
    }

    pub async fn delete(&self, app: &App, name: &str) -> Result<()> {
        let _guard = self.one_at_a_time.lock().await;
        let player = self.get(name)?;
        let config = app.saved_players.update(|players| players.remove(name))?;
        halt(&player, StopReason::User).await;
        self.list.lock().remove(name);
        self.changed();
        if let Some(config) = config {
            forget_identity(app, &config.identity_id);
        }
        tracing::info!("Player '{name}' deleted");
        Ok(())
    }

    /// Saves the edit before publishing a new name or volume.
    pub async fn change_config(
        &self,
        app: &App,
        name: &str,
        new_name: Option<&str>,
        volume: Option<u8>,
        change: impl FnOnce(&mut PlayerConfig) -> bool,
    ) -> Result<(String, bool)> {
        let _guard = self.one_at_a_time.lock().await;
        let player = self.get(name)?;
        let new_name = new_name
            .map(valid_name)
            .transpose()?
            .unwrap_or_else(|| name.into());
        let renamed = new_name != name;
        if renamed && self.list.lock().contains_key(&new_name) {
            return Err(Error::conflict(format!(
                "Player '{new_name}' already exists"
            )));
        }
        let mut pending = player.pending_controls.lock();
        let restart = app
            .saved_players
            .update(|players| {
                players.remove(name).map(|mut config| {
                    config.name.clone_from(&new_name);
                    if let Some(volume) = volume {
                        config.volume = Some(volume.into());
                    }
                    let restart = change(&mut config);
                    players.insert(new_name.clone(), config);
                    restart
                })
            })?
            .ok_or_else(|| Error::not_found(format!("Player '{name}' not found")))?;
        if renamed {
            *player.name.lock() = new_name.clone();
            let mut list = self.list.lock();
            list.remove(name);
            list.insert(new_name.clone(), player.clone());
            tracing::info!("Player '{name}' renamed to '{new_name}'");
        }
        if let Some(volume) = volume {
            player.queue_controls(
                &mut pending,
                ControlUpdate {
                    volume: Some(volume),
                    ..ControlUpdate::default()
                },
            );
        }
        self.changed();
        Ok((new_name, renamed || restart))
    }

    pub fn control(&self, app: &App, name: &str, update: ControlUpdate) -> Result<()> {
        self.get(name)?.request_controls(app, update)
    }

    pub fn views(&self, app: &App) -> Vec<Value> {
        let names: Vec<String> = self.list.lock().keys().cloned().collect();
        names
            .iter()
            .filter_map(|name| self.view(app, name).ok())
            .collect()
    }

    pub fn view(&self, app: &App, name: &str) -> Result<Value> {
        let player = self.get(name)?;
        let config = saved(app, name)?;
        let status = player.status.lock().clone();
        let controls = *player.controls.borrow();
        let device = app.devices.for_player(&config.device);
        let capabilities = device.and_then(|device| device.capabilities);
        let format = formats::resolve(config.advertised_format.as_deref(), capabilities.as_ref());
        let connected = matches!(status.state, State::Connected | State::Playing);
        Ok(json!({
            "name": name,
            "state": format!("{:?}", status.state),
            "device": Some(&config.device).filter(|device| !device.is_empty()),
            // The first part of the id also names the folder with the key.
            "clientId": format!("sendspin-{}", &config.identity_id[..8]),
            "serverUrl": config.server,
            "serverName": status.server_name,
            "connectedAddress": status.address,
            "volume": controls.volume,
            "startupVolume": config.volume(),
            "isMuted": controls.muted,
            "delayMs": controls.delay_ms,
            "outputLatencyMs": session::BUFFER_MS,
            "createdAt": status.created_at,
            "connectedAt": status.connected_at,
            "errorMessage": status.error,
            "isClockSynced": status.stats.clock_synced,
            "metrics": connected.then(|| json!({
                "bufferLevel": status.stats.queued_ms,
                "bufferCapacity": app.settings.read(|settings| settings.buffer_seconds) * 1000,
                "samplesPlayed": status.stats.frames_rendered,
                "underruns": status.stats.underruns,
                "overruns": 0,
            })),
            "deviceCapabilities": capabilities,
            "isPendingReconnection": matches!(
                status.state,
                State::Reconnecting | State::WaitingForServer | State::WaitingForDevice
            ),
            "autoResume": config.auto_resume,
            "reconnectionAttempts": status.attempts,
            "nextReconnectionAttempt": status.next_attempt,
            "advertisedFormat": config.advertised_format,
            "currentTrack": status.track.map(|track| json!({
                "title": track.title,
                "artist": track.artist,
                "album": track.album,
                "artworkUrl": track.artwork_url,
                "durationSeconds": track.duration_ms.map(|ms| ms as f64 / 1000.0),
                "positionSeconds": track.position_ms.map(|ms| ms as f64 / 1000.0),
            })),
            "preferredFormatLabel": format.label(),
            "receivingFormatLabel": status.stream.map(|(codec, rate, depth)| formats::label(&codec, rate, depth)),
        }))
    }

    pub fn stats(&self, app: &App, name: &str) -> Result<Value> {
        let player = self.get(name)?;
        let config = saved(app, name)?;
        let status = player.status.lock().clone();
        let delay_ms = player.controls.borrow().delay_ms;
        let device = app.devices.for_player(&config.device);
        let stats = status.stats;
        let capacity_ms = u64::from(app.settings.read(|settings| settings.buffer_seconds)) * 1000;
        let rate = status.stream.as_ref().map_or(0, |(_, rate, _)| *rate);
        let channels = if status.stream.is_some() {
            session::CHANNELS
        } else {
            0
        };
        let input = status.stream.as_ref().map_or("--".into(), |(codec, ..)| {
            format!("{} {rate}Hz {channels}ch", codec.to_uppercase())
        });
        let output = if rate == 0 {
            "--".into()
        } else {
            format!("FLOAT32 {rate}Hz {channels}ch")
        };
        let within_tolerance = stats.sync_error_us.abs() <= 1000;
        Ok(json!({
            "playerName": name,
            "audioFormat": {
                "inputFormat": input,
                "inputSampleRate": rate,
                "inputChannels": channels,
                "inputBitrate": null,
                "outputFormat": output,
                "outputSampleRate": rate,
                "outputChannels": session::CHANNELS,
                "outputBitDepth": 32,
                "hardwareFormat": device.as_ref().and_then(|d| d.sample_format.as_ref()).map(|f| f.to_uppercase()),
                "hardwareSampleRate": device.as_ref().map(|d| d.default_sample_rate),
                "hardwareBitDepth": device.as_ref().and_then(|d| d.bit_depth),
            },
            "sync": {
                "syncErrorMs": stats.sync_error_us as f64 / 1000.0,
                "isWithinTolerance": within_tolerance,
                "isPlaybackActive": stats.rendering,
            },
            "buffer": {
                "bufferedMs": stats.queued_ms,
                "targetMs": capacity_ms,
                "underruns": stats.underruns,
                "overruns": 0,
            },
            "clockSync": {
                "isSynchronized": stats.clock_synced,
                "clockOffsetMs": stats.clock_offset_ms,
                "uncertaintyMs": stats.clock_uncertainty_ms,
                "driftRatePpm": stats.clock_drift_ppm,
                "isDriftReliable": stats.clock_drift_used,
                "measurementCount": stats.clock_samples,
                "outputLatencyMs": session::BUFFER_MS,
                "staticDelayMs": delay_ms,
                "timingSource": "monotonic",
            },
            "throughput": {
                "samplesWritten": stats.frames_received,
                "samplesRead": stats.frames_rendered,
                "samplesDroppedOverflow": 0,
            },
            "correction": {
                "mode": match stats.sync_error_us {
                    _ if within_tolerance => "None",
                    late if late > 0 => "Dropping",
                    _ => "Inserting",
                },
                "framesDropped": stats.frames_dropped,
                "framesInserted": stats.frames_inserted,
                "thresholdMs": 1,
            },
            "diagnostics": {
                "state": match (stats.rendering, stats.queued_ms) {
                    (true, _) => "Playing",
                    (false, 0) => "Empty",
                    (false, _) => "Waiting for scheduled start",
                },
                "fillPercent": (stats.queued_ms * 100 / capacity_ms.max(1)).min(100),
                "hasReceivedSamples": stats.frames_received > 0,
                "elapsedSinceFirstReadMs": -1,
                "elapsedSinceLastSuccessMs": -1,
                "droppedOverflow": 0,
                "pipelineState": format!("{:?}", status.state),
                "smoothedSyncErrorUs": stats.sync_error_us,
            },
            "sdkVersion": session::LIBRARY,
            "serverTime": jiff::Zoned::now().strftime("%H:%M:%S").to_string(),
        }))
    }

    /// Tells the browsers about changes, at most ten times a second.
    /// Name and sink of every player that plays right now.
    fn playing(&self, app: &App) -> Vec<(String, String)> {
        let playing = |player: &Player| player.status.lock().state == State::Playing;
        let names: Vec<String> = {
            let list = self.list.lock();
            let playing = list.iter().filter(|(_, player)| playing(player));
            playing.map(|(name, _)| name.clone()).collect()
        };
        names
            .into_iter()
            .filter_map(|name| {
                let setting = saved(app, &name).ok()?.device;
                let device = app.devices.for_player(&setting);
                Some((name, device.map_or(setting, |device| device.id)))
            })
            .collect()
    }

    pub async fn broadcast(&self, app: &App) {
        loop {
            self.changed.notified().await;
            app.triggers.sync(self.playing(app));
            app.status.send(
                "PlayerStatusUpdate",
                &[json!({ "players": self.views(app) })],
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn valid_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        Err(Error::bad_request("Player name cannot be empty."))
    } else if name.chars().count() > 100 {
        Err(Error::bad_request(
            "Player name must be between 1 and 100 characters.",
        ))
    } else if name.chars().any(char::is_control) {
        Err(Error::bad_request(
            "Player name cannot contain control characters.",
        ))
    } else {
        Ok(name.into())
    }
}

fn saved(app: &App, name: &str) -> Result<PlayerConfig> {
    app.saved_players
        .read(|players| players.get(name).cloned())
        .ok_or_else(|| Error::not_found(format!("Player '{name}' not found")))
}

/// The folder with the key that identifies a client to the server.
pub fn identity_dir(app: &App, id: &str) -> std::path::PathBuf {
    app.env.config_dir.join("identities").join(id)
}

pub fn forget_identity(app: &App, id: &str) {
    let identity = identity_dir(app, id);
    if let Err(error) = std::fs::remove_dir_all(&identity) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!("{} was not removed: {error}", identity.display());
        }
    }
}

/// Starts the task with the saved start volume.
fn launch(app: &Arc<App>, player: &Arc<Player>) -> Result<()> {
    let mut pending = player.pending_controls.lock();
    let config = saved(app, &player.name())?;
    *pending = ControlUpdate::default();
    player
        .controls
        .send_replace(Player::start_controls(&config));
    drop(pending);
    player.update(|status| *status = Status::new(State::Starting));
    let task = Task::spawn(|stop| run(app.clone(), player.clone(), stop));
    *player.task.lock() = Some(task);
    Ok(())
}

async fn halt(player: &Player, reason: StopReason) {
    let task = player.task.lock().take();
    if let Some(task) = task {
        task.end(reason).await;
    }
    player.update(|status| {
        *status = Status {
            created_at: std::mem::take(&mut status.created_at),
            ..Status::new(State::Stopped)
        }
    });
}

/// Finds device and server, plays, and starts over whenever one of them is lost.
async fn run(app: Arc<App>, player: Arc<Player>, mut stop: oneshot::Receiver<StopReason>) {
    let mut sinks = app.devices.subscribe();
    let mut failures = 0u32;
    // The device disappeared during playback, and the user wants the music back.
    let mut resume = false;
    loop {
        // A refresh can rename the saved assignment and replace the sink under its old name.
        let refreshing = tokio::select! {
            guard = app.devices.refreshing.lock() => guard,
            _ = &mut stop => return,
        };
        let name = player.name();
        let config = saved(&app, &name);
        let device = config
            .as_ref()
            .ok()
            .and_then(|config| app.devices.for_player(&config.device));
        drop(refreshing);
        let Ok(config) = config else {
            // It is being renamed or deleted right now.
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(100)) => continue,
                _ = &mut stop => return,
            }
        };

        let Some(device) = device else {
            player.set_state(
                State::WaitingForDevice,
                Some("Audio device disconnected. Playback continues when it is back.".into()),
            );
            tokio::select! {
                _ = sinks.changed() => continue,
                _ = &mut stop => return,
            }
        };

        let servers = match &config.server {
            Some(url) => vec![url.clone()],
            None => {
                if failures == 0 {
                    player.set_state(State::WaitingForServer, None);
                }
                tokio::select! {
                    servers = app.discovery.servers() => servers,
                    _ = &mut stop => return,
                }
            }
        };

        let hosts: Vec<_> = servers.iter().map(|server| session::host(server)).collect();
        let unreachable = format!(
            "Cannot connect to Music Assistant at {}. Is it running? The log has the details.",
            hosts.join(" or ")
        );
        let job = Job {
            name: name.clone(),
            servers,
            sink: device.clone(),
            identity: identity_dir(&app, &config.identity_id),
            format: formats::resolve(
                config.advertised_format.as_deref(),
                device.capabilities.as_ref(),
            ),
            buffer_seconds: app.settings.read(|settings| settings.buffer_seconds),
            mock: app.env.mock,
        };
        let result = session::run(job, &mut resume, &app, &player, &mut stop).await;
        let was_playing = player.status.lock().state == State::Playing;
        let was_connected = player.status.lock().connected_at.is_some();
        if was_connected {
            failures = 0;
        }
        let mut shown = None;
        let error = match result {
            Ok(End::Stopped) => return,
            Ok(End::SinkGone) => {
                tracing::warn!("Player '{name}' lost its audio device {}", device.id);
                resume |= was_playing && config.auto_resume;
                player.update(|status| *status = Status::again(status, State::WaitingForDevice));
                continue;
            }
            Ok(End::NoConnection(error)) => {
                shown = Some(unreachable);
                error
            }
            Ok(End::Closed) => "The server closed the connection.".to_string(),
            Ok(End::Frozen) => "The server does not answer any more.".to_string(),
            Err(error) => error.to_string(),
        };
        let pause = Duration::from_secs(1 << failures.min(5)).min(MAX_RETRY_PAUSE);
        failures += 1;
        tracing::warn!(
            "Player '{name}': {error} Next attempt in {} s.",
            pause.as_secs()
        );
        player.update(|status| {
            *status = Status::again(status, State::Reconnecting);
            status.error = Some(shown.unwrap_or(error));
            status.attempts = Some(failures);
            status.next_attempt = jiff::Timestamp::now()
                .checked_add(pause)
                .ok()
                .map(|t| t.to_string());
        });
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            _ = &mut stop => return,
        }
    }
}

impl Status {
    /// Forgets the connection but not when the player was started.
    fn again(old: &Self, state: State) -> Self {
        Self {
            created_at: old.created_at.clone(),
            ..Self::new(state)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_delay_saved_during_restart_is_used_by_the_new_task() {
        let (dir, app) = crate::line_in::tests::mock_app();
        let config = PlayerConfig {
            name: "Kitchen".into(),
            identity_id: crate::config::new_id(),
            autostart: false,
            ..PlayerConfig::default()
        };
        app.saved_players
            .update(|players| players.insert(config.name.clone(), config))
            .unwrap();
        app.players.autostart(&app).await;
        let player = app.players.get("Kitchen").unwrap();
        let (stopping, wait_for_stop) = oneshot::channel();
        let (finish_stop, finish) = oneshot::channel();
        *player.task.lock() = Some(Task::spawn(|stop| async move {
            stop.await.unwrap();
            stopping.send(()).unwrap();
            finish.await.unwrap();
        }));
        let restart = {
            let app = app.clone();
            tokio::spawn(async move { app.players.restart(&app, "Kitchen").await.unwrap() })
        };
        wait_for_stop.await.unwrap();
        app.players
            .control(
                &app,
                "Kitchen",
                ControlUpdate {
                    output_delay_ms: Some(125),
                    ..ControlUpdate::default()
                },
            )
            .unwrap();
        finish_stop.send(()).unwrap();
        let restarted = restart.await.unwrap();
        app.players.stop("Kitchen").await.unwrap();
        let saved = crate::config::YamlFile::<crate::config::Players>::load(&dir, "players.yaml");
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(saved.read(|players| players["Kitchen"].delay()), 125);
        assert_eq!(restarted["delayMs"], 125);
    }

    #[tokio::test]
    async fn a_missing_server_is_explained_without_technical_terms() {
        let (dir, app) = crate::line_in::tests::mock_app();
        crate::devices::refresh(&app).await.unwrap();
        let new = NewPlayer {
            name: "Bath".into(),
            device: String::new(),
            server: Some("ws://127.0.0.1:1/sendspin".into()),
            volume: 20,
            delay_ms: 0,
            advertised_format: None,
            buffer_size_ms: 100,
        };
        app.players.create(&app, new, None).await.unwrap();
        let error = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let view = app.players.view(&app, "Bath").unwrap();
                if let Some(error) = view["errorMessage"].as_str() {
                    break error.to_string();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        assert_eq!(
            error.await.unwrap(),
            "Cannot connect to Music Assistant at 127.0.0.1:1. Is it running? The log has the details."
        );
        app.players.stop("Bath").await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
