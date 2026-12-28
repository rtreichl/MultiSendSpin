//! One connection to a Sendspin server, playing on one PulseAudio sink.

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait};
use parking_lot::Mutex;
use sendspin::audio::decode::{Decoder, StreamDecoder};
use sendspin::audio::{
    AppliedControls, AudioBuffer, AudioFormat, CommitRejected, ControlUpdate, InstallRejected,
    PlayerEvent, PlayerSession, SyncedPlayer, SyncedPlayerConfig,
};
use sendspin::protocol::messages::{
    AudioFormatSpec, GoodbyeReason, MetadataState, PlayerState, PlayerStateCommand,
    PlayerV1Support, StreamPlayerConfig,
};
use sendspin::sync::ClockSync;
use sendspin::{FileStore, ProtocolClient, ProtocolClientBuilder};
use tokio::sync::oneshot;

use super::{Controls, Player, State, Stats, StopReason, Track};
use crate::app::App;
use crate::audio::formats::Format;
use crate::devices::Device;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

pub const LIBRARY: &str = "sendspin-rs 0.4.0";
pub const CHANNELS: u8 = 2;
/// Audio that PulseAudio holds: two halves of 100 ms. Shorter ones stuttered under load.
pub const BUFFER_MS: u32 = 200;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RESUME_WITHIN: Duration = Duration::from_secs(15);
/// The library measures the server's clock every 4 s, so this is several missed answers.
pub const FROZEN_AFTER: Duration = Duration::from_secs(20);

pub struct Job {
    pub name: String,
    /// Tried in this order.
    pub servers: Vec<String>,
    pub sink: Device,
    /// Folder with the key that gives the player its identity in Music Assistant.
    pub identity: PathBuf,
    pub format: Format,
    pub buffer_seconds: u32,
    pub mock: bool,
}

/// Why a session ended, except for errors while it was running.
pub enum End {
    Stopped,
    /// With the technical reason.
    NoConnection(String),
    SinkGone,
    Closed,
    Frozen,
}

/// `192.168.1.2:8927` of `ws://192.168.1.2:8927/sendspin`
pub fn host(server: &str) -> &str {
    let rest = server.split_once("://").map_or(server, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

/// `resume` asks the server to continue the music. It stays set until that has happened.
pub async fn run(
    job: Job,
    resume: &mut bool,
    app: &App,
    player: &Player,
    stop: &mut oneshot::Receiver<StopReason>,
) -> Result<End> {
    let mut sinks = app.devices.subscribe();
    let present = |devices: &[Device]| devices.iter().any(|sink| sink.same_output(&job.sink));
    if !present(&sinks.borrow_and_update()) {
        return Ok(End::SinkGone);
    }
    // Subscribed before connecting, so a change in between is not lost.
    let mut wanted = player.controls.subscribe();
    let first = {
        let mut pending = player.pending_controls.lock();
        *pending = ControlUpdate::default();
        *wanted.borrow_and_update()
    };
    let (client, server) = tokio::select! {
        connected = connect(&job, first) => match connected {
            Ok(connected) => connected,
            Err(error) => return Ok(End::NoConnection(error.to_string())),
        },
        _ = &mut *stop => return Ok(End::Stopped),
    };
    let server_name = client.server_hello().name.clone();
    tracing::info!(
        "Player '{}' connected to {server_name} at {server}",
        job.name
    );
    player.update(|status| {
        *status = super::Status::again(status, State::Connected);
        status.server_name = Some(server_name);
        status.address = Some(host(&server).into());
        status.connected_at = Some(super::now());
    });

    let conn = client.split();
    drop(conn.artwork);
    drop(conn.visualizer);
    // Unread messages would pile up.
    drop(conn.messages);
    let mut server_state = conn.server_state;
    let mut session = conn.player.attach_empty();
    let mut applied = session.controls();
    let mut delivery = ControlDelivery::new(controls(&applied.borrow()));
    let mut playback = Playback {
        sink: job.sink.id.clone(),
        mock: job.mock,
        clock: conn.clock_sync.clone(),
        output: None,
        decoder: None,
        format: None,
        lost: false,
        frames_received: 0,
    };
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let connected = Instant::now();
    let mut last_answer = connected;

    let result = loop {
        tokio::select! {
            event = session.recv() => match event {
                None => break Ok(End::Closed),
                Some(event) => {
                    // A stream event and the device list update can be ready at the same time.
                    if matches!(&event, PlayerEvent::Start(_) | PlayerEvent::OutputLost(_))
                        && !present(&sinks.borrow())
                    {
                        break Ok(End::SinkGone);
                    }
                    if let Err(error) = playback.handle(&mut session, player, event) {
                        // PulseAudio may report the loss before the list of sinks changes.
                        break if playback.lost { Ok(End::SinkGone) } else { Err(error) };
                    }
                },
            },
            // From the web UI. The library reports the change to the server.
            Ok(()) = wanted.changed() => {
                delivery.observe(app, player, controls(&applied.borrow_and_update()));
                if let Err(error) = delivery.send(player, |update| session.update_controls(update)) {
                    tracing::warn!("Player '{}': {error}", job.name);
                }
            }
            // From the server, or the echo of the change above.
            Ok(()) = applied.changed() => {
                delivery.observe(app, player, controls(&applied.borrow_and_update()));
            }
            Ok(()) = server_state.changed() => {
                let track = server_state.borrow_and_update().metadata.as_ref().map(track);
                if player.status.lock().track != track {
                    player.update(|status| status.track = track);
                }
            }
            Ok(()) = sinks.changed() => {
                if !present(&sinks.borrow_and_update()) {
                    break Ok(End::SinkGone);
                }
            }
            _ = tick.tick() => {
                if delivery.retry != ControlUpdate::default() {
                    delivery.observe(app, player, controls(&applied.borrow_and_update()));
                    if let Err(error) = delivery.send(player, |update| session.update_controls(update)) {
                        tracing::warn!("Player '{}': {error}", job.name);
                    }
                }
                if !conn.clock_sync.lock().is_stale() {
                    last_answer = Instant::now();
                } else if last_answer.elapsed() > FROZEN_AFTER {
                    break Ok(End::Frozen);
                }
                let stats = playback.stats();
                let synced = stats.clock_synced;
                let was_synced = std::mem::replace(&mut player.status.lock().stats, stats).clock_synced;
                if synced != was_synced {
                    player.changed.notify_one();
                }
                // The server ignores the request until it lists it. Later on it would surprise the user.
                *resume &= connected.elapsed() < RESUME_WITHIN;
                let can_play = server_state.borrow().controller.as_ref()
                    .is_some_and(|c| c.supported_commands.iter().any(|command| command == "play"));
                if synced && can_play && std::mem::take(resume) {
                    tracing::info!("Player '{}' asks the server to continue", job.name);
                    if let Err(error) = conn.controller.play().await {
                        tracing::warn!("Player '{}' could not continue: {error}", job.name);
                    }
                }
            }
            reason = &mut *stop => {
                let reason = match reason {
                    Ok(StopReason::User) => GoodbyeReason::UserRequest,
                    Ok(StopReason::Restart) => GoodbyeReason::Restart,
                    Ok(StopReason::Shutdown) | Err(_) => GoodbyeReason::Shutdown,
                };
                session.shutdown().await;
                drop(playback);
                let _ = conn.guard.disconnect(reason).await;
                return Ok(End::Stopped);
            }
        }
    };
    session.shutdown().await;
    drop(playback);
    if matches!(result, Ok(End::SinkGone)) {
        let _ = conn.guard.disconnect(GoodbyeReason::Restart).await;
    }
    result
}

async fn connect(job: &Job, controls: Controls) -> Result<(ProtocolClient, String)> {
    let depth = job.format.depth.unwrap_or(16);
    let builder = ProtocolClientBuilder::builder()
        .persistence(Arc::new(FileStore::new(&job.identity)))
        // Music Assistant lets players in without a PIN.
        .unpaired_access(true)
        .name(job.name.clone())
        .product_name(Some("MultiSendSpin".to_string()))
        .software_version(Some(env!("CARGO_PKG_VERSION").to_string()))
        .metadata()
        .controller()
        .player_v1_support(PlayerV1Support {
            // The most the server sends ahead, uncompressed.
            buffer_capacity: job.buffer_seconds
                * job.format.rate
                * u32::from(CHANNELS)
                * u32::from(depth)
                / 8,
            supported_formats: vec![AudioFormatSpec {
                codec: job.format.codec.into(),
                channels: CHANNELS,
                sample_rate: job.format.rate,
                bit_depth: depth,
            }],
            supported_commands: vec!["volume".into(), "mute".into()],
        })
        .initial_player_state(PlayerState {
            volume: Some(controls.volume),
            muted: Some(controls.muted),
            output_delay_ms: controls.delay_ms,
            required_lead_time_ms: 500,
            min_buffer_ms: 500,
            supported_commands: vec![
                PlayerStateCommand::Volume,
                PlayerStateCommand::Mute,
                PlayerStateCommand::SetOutputDelay,
            ],
            format: None,
        })
        .build();
    connect_any(&builder, &job.servers, |_| true)
        .await
        .map_err(|error| error.details.into())
}

#[derive(Debug)]
pub struct ConnectFailure {
    pub details: String,
    pub unknown_server: bool,
}

impl ConnectFailure {
    fn record(last: &mut Option<Self>, details: String, unknown_server: bool) {
        // A rejected identity doesn't tell us who was at an address that failed to answer.
        if !unknown_server || last.as_ref().is_none_or(|error| error.unknown_server) {
            *last = Some(Self {
                details,
                unknown_server,
            });
        }
    }
}

/// Tries the addresses in order and returns the one that answered. `accept` gets the key of the
/// server, which the connection has verified.
pub async fn connect_any(
    builder: &ProtocolClientBuilder,
    servers: &[String],
    accept: impl Fn(&str) -> bool,
) -> std::result::Result<(ProtocolClient, String), ConnectFailure> {
    let mut last_error = None;
    for server in servers {
        let (details, unknown_server) =
            match tokio::time::timeout(CONNECT_TIMEOUT, builder.clone().connect(server.as_str()))
                .await
            {
                Ok(Ok(client)) if accept(client.server_id()) => {
                    return Ok((client, server.clone()));
                }
                Ok(Ok(client)) => {
                    let goodbye = client.split().guard;
                    let goodbye = goodbye.disconnect(GoodbyeReason::AnotherServer);
                    let _ = tokio::time::timeout(CONNECT_TIMEOUT, goodbye).await;
                    (format!("{server} is another server."), true)
                }
                Ok(Err(error)) => (format!("{server}: {error}."), false),
                Err(_) => (format!("{server} does not answer."), false),
            };
        ConnectFailure::record(&mut last_error, details, unknown_server);
    }
    Err(last_error.unwrap_or_else(|| ConnectFailure {
        details: "No server address.".into(),
        unknown_server: false,
    }))
}

struct ControlDelivery {
    applied: Controls,
    // Failed fields can be retried, but aren't overlaid on observed server values.
    retry: ControlUpdate,
}

impl ControlDelivery {
    fn new(applied: Controls) -> Self {
        Self {
            applied,
            retry: ControlUpdate::default(),
        }
    }

    fn observe(&mut self, app: &App, player: &Player, new: Controls) {
        let old = std::mem::replace(&mut self.applied, new);
        if new.volume != old.volume {
            self.retry.volume = None;
        }
        if new.muted != old.muted {
            self.retry.muted = None;
        }
        if new.delay_ms != old.delay_ms {
            self.retry.output_delay_ms = None;
        }
        if new != old {
            adopt(app, player, new);
        }
    }

    fn send<E>(
        &mut self,
        player: &Player,
        send: impl FnOnce(ControlUpdate) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let pending = std::mem::take(&mut *player.pending_controls.lock());
        self.retry = ControlUpdate {
            volume: pending.volume.or(self.retry.volume),
            muted: pending.muted.or(self.retry.muted),
            output_delay_ms: pending.output_delay_ms.or(self.retry.output_delay_ms),
        };
        if self.retry != ControlUpdate::default() {
            send(self.retry)?;
            self.retry = ControlUpdate::default();
        }
        Ok(())
    }
}

fn controls(applied: &AppliedControls) -> Controls {
    Controls {
        volume: applied.volume,
        muted: applied.muted,
        delay_ms: applied.output_delay_ms,
    }
}

/// Shows a change that came from the server, and keeps a new delay for the next start.
fn adopt(app: &App, player: &Player, new: Controls) {
    let pending = player.pending_controls.lock();
    let old = *player.controls.borrow();
    let new = new.with(*pending);
    if old == new {
        return;
    }
    player.controls.send_replace(new);
    player.changed.notify_one();
    if old.delay_ms != new.delay_ms {
        if let Err(error) = player.save_delay(app, new.delay_ms) {
            tracing::error!("{error}");
        }
    }
}

fn track(state: &MetadataState) -> Track {
    Track {
        title: state.title.clone(),
        artist: state.artist.clone(),
        album: state.album.clone(),
        artwork_url: state.artwork_url.clone(),
        duration_ms: state
            .progress
            .as_ref()
            .map(|progress| progress.track_duration),
        position_ms: state
            .progress
            .as_ref()
            .map(|progress| progress.track_progress),
    }
}

/// Closes the stream on a thread of its own. Closing waits for PulseAudio, and a tokio
/// thread that waits can stop the web server and every other player.
struct Output(Option<SyncedPlayer>);

impl Drop for Output {
    fn drop(&mut self) {
        let player = self.0.take();
        std::thread::spawn(move || drop(player));
    }
}

struct Playback {
    sink: String,
    mock: bool,
    clock: Arc<Mutex<ClockSync>>,
    output: Option<Output>,
    /// Chunks received before a format change still need the old decoder.
    decoder: Option<(StreamDecoder, StreamPlayerConfig)>,
    /// The format of the current stream.
    format: Option<AudioFormat>,
    /// The sink disappeared and could not be opened again.
    lost: bool,
    frames_received: u64,
}

impl Playback {
    fn handle(
        &mut self,
        session: &mut PlayerSession,
        player: &Player,
        event: PlayerEvent,
    ) -> Result<()> {
        match event {
            PlayerEvent::Start(config) => {
                let format = StreamDecoder::new(&config)?.format().clone();
                let reusable =
                    self.output
                        .as_ref()
                        .and_then(|o| o.0.as_ref())
                        .is_some_and(|output| {
                            output.format().sample_rate == format.sample_rate
                                && output.format().channels == format.channels
                        });
                if !reusable {
                    self.open(session, &format)?;
                }
                tracing::info!(
                    "{}: playing {:?} {} Hz",
                    self.sink,
                    format.codec,
                    format.sample_rate
                );
                self.format = Some(format);
                let depth = (config.codec != "opus").then_some(config.bit_depth);
                player.update(|status| {
                    status.state = State::Playing;
                    status.stream = Some((config.codec.clone(), config.sample_rate, depth));
                });
            }
            PlayerEvent::Audio(work) => {
                let Some(config) = work.format() else {
                    return Ok(());
                };
                if self
                    .decoder
                    .as_ref()
                    .is_none_or(|(_, epoch)| epoch != config)
                {
                    self.decoder = Some((StreamDecoder::new(config)?, config.clone()));
                }
                let (decoder, _) = self.decoder.as_ref().expect("set above");
                let buffer = AudioBuffer {
                    timestamp: work.timestamp(),
                    samples: decoder.decode(work.data())?,
                    format: decoder.format().clone(),
                };
                self.frames_received +=
                    buffer.samples.len() as u64 / u64::from(buffer.format.channels);
                // A failed device arrives as the next `OutputLost` event.
                if let Err(CommitRejected::Output(error)) = work.commit(buffer) {
                    tracing::warn!("{}: output rejected audio: {error}", self.sink);
                }
            }
            PlayerEvent::OutputLost(error) => {
                tracing::warn!("{}: output lost: {error}", self.sink);
                self.output = None;
                if let Some(format) = self.format.clone() {
                    self.lost = true;
                    self.open(session, &format)?;
                    self.lost = false;
                }
            }
            // The library has already emptied the output queue.
            PlayerEvent::Clear => {}
            PlayerEvent::End => {
                session.release_output()?;
                self.output = None;
                self.decoder = None;
                self.format = None;
                player.update(|status| {
                    status.state = State::Connected;
                    status.stream = None;
                });
            }
        }
        Ok(())
    }

    fn open(&mut self, session: &mut PlayerSession, format: &AudioFormat) -> Result<()> {
        if let Err(error) = session.release_output() {
            tracing::warn!("{}: clearing the old output failed: {error}", self.sink);
        }
        self.output = None;
        // Without an output the library discards the audio.
        if self.mock {
            return Ok(());
        }
        let output = tokio::task::block_in_place(|| {
            Ok::<_, Box<dyn Error + Send + Sync>>(SyncedPlayer::new(
                format.clone(),
                self.clock.clone(),
                SyncedPlayerConfig {
                    device: Some(find_sink(&self.sink)?),
                    // PulseAudio queues two of these; its own default is far larger.
                    buffer_size: Some(format.sample_rate * BUFFER_MS / 2000),
                    ..SyncedPlayerConfig::new()
                },
            )?)
        })?;
        match session
            .begin_output_install()
            .and_then(|permit| permit.install(output.control()))
        {
            Ok(()) => self.output = Some(Output(Some(output))),
            // The next `recv` returns `None` and ends the session.
            Err(InstallRejected::Closed) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn stats(&self) -> Stats {
        let clock = self.clock.lock();
        let estimate = clock.estimate();
        let mut stats = Stats {
            clock_synced: clock.is_synchronized(),
            clock_offset_ms: estimate.offset_us / 1000.0,
            // Unknown at first, and JSON has no infinity.
            clock_uncertainty_ms: if estimate.samples == 0 {
                1000.0
            } else {
                estimate.uncertainty_us / 1000.0
            },
            clock_drift_ppm: estimate.drift_ppm,
            clock_drift_used: estimate.drift_used,
            clock_samples: estimate.samples,
            frames_received: self.frames_received,
            ..Stats::default()
        };
        drop(clock);
        if let Some(Output(Some(output))) = &self.output {
            let output = output.stats();
            stats.rendering = output.rendering;
            stats.sync_error_us = output.sync_error_us;
            stats.queued_ms = output.queued_us / 1000;
            stats.underruns = output.underruns;
            stats.frames_rendered = output.frames_rendered;
            stats.frames_inserted = output.frames_inserted;
            stats.frames_dropped = output.frames_dropped;
        }
        stats
    }
}

fn find_sink(name: &str) -> Result<cpal::Device> {
    cpal::host_from_id(cpal::HostId::PulseAudio)?
        .output_devices()?
        .find(|device| device.id().is_ok_and(|id| id.id() == name))
        .ok_or_else(|| format!("output {name} not found").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PlayerConfig;

    #[test]
    fn an_unknown_server_does_not_hide_an_unreachable_candidate() {
        let wrong_key = ("unknown server".to_string(), true);
        let unreachable = ("unreachable candidate".to_string(), false);
        for attempts in [
            [wrong_key.clone(), unreachable.clone()],
            [unreachable.clone(), wrong_key.clone()],
            [wrong_key.clone(), wrong_key.clone()],
        ] {
            let mut last = None;
            let expected = if attempts.iter().all(|(_, unknown)| *unknown) {
                &wrong_key
            } else {
                &unreachable
            };
            for (details, unknown) in attempts {
                ConnectFailure::record(&mut last, details, unknown);
            }
            let error = last.unwrap();
            assert_eq!(
                (&error.details, error.unknown_server),
                (&expected.0, expected.1)
            );
        }
    }

    #[test]
    fn a_failed_control_update_is_retried_without_another_local_change() {
        let (dir, app) = crate::line_in::tests::mock_app();
        let player = Player::new("Kitchen", &PlayerConfig::default(), Default::default());
        let mut delivery = ControlDelivery::new(*player.controls.borrow());
        let update = ControlUpdate {
            volume: Some(40),
            ..ControlUpdate::default()
        };
        player.request_controls(&app, update).unwrap();
        assert!(delivery.send(&player, |_| Err(())).is_err());
        let mut retried = None;
        delivery
            .send(&player, |update| {
                retried = Some(update);
                Ok::<_, ()>(())
            })
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(retried, Some(update));
        assert_eq!(delivery.retry, ControlUpdate::default());
    }

    #[test]
    fn a_failed_control_update_does_not_override_later_server_values() {
        let (dir, app) = crate::line_in::tests::mock_app();
        let player = Player::new("Kitchen", &PlayerConfig::default(), Default::default());
        let mut delivery = ControlDelivery::new(*player.controls.borrow());
        player
            .request_controls(
                &app,
                ControlUpdate {
                    volume: Some(40),
                    muted: Some(true),
                    ..ControlUpdate::default()
                },
            )
            .unwrap();
        assert_eq!(
            delivery.send(&player, |_| Err("send failed")),
            Err("send failed")
        );
        delivery.observe(
            &app,
            &player,
            Controls {
                volume: 60,
                ..delivery.applied
            },
        );
        delivery
            .send(&player, |retry| {
                assert_eq!(
                    retry,
                    ControlUpdate {
                        muted: Some(true),
                        ..ControlUpdate::default()
                    }
                );
                Ok::<_, ()>(())
            })
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(player.controls.borrow().volume, 60);
    }

    #[test]
    fn an_applied_echo_cannot_overwrite_a_newer_local_delay() {
        let (dir, app) = crate::line_in::tests::mock_app();
        let config = PlayerConfig {
            name: "Kitchen".into(),
            ..PlayerConfig::default()
        };
        app.saved_players
            .update(|players| players.insert(config.name.clone(), config.clone()))
            .unwrap();
        let player = Player::new(&config.name, &config, Default::default());
        let delay = |ms| ControlUpdate {
            output_delay_ms: Some(ms),
            ..ControlUpdate::default()
        };
        player.request_controls(&app, delay(60)).unwrap();
        let echo = *player.controls.borrow();
        player.request_controls(&app, delay(125)).unwrap();

        // A server volume change in the same snapshot should still be adopted.
        adopt(&app, &player, Controls { volume: 42, ..echo });
        assert_eq!(
            *player.controls.borrow(),
            Controls {
                volume: 42,
                delay_ms: 125,
                ..echo
            }
        );
        assert_eq!(
            app.saved_players.read(|players| players["Kitchen"].delay()),
            125
        );
        assert_eq!(player.pending_controls.lock().output_delay_ms, Some(125));

        // Once the local request has been applied, a later server delay is authoritative again.
        *player.pending_controls.lock() = ControlUpdate::default();
        adopt(
            &app,
            &player,
            Controls {
                delay_ms: 150,
                ..echo
            },
        );
        assert_eq!(
            app.saved_players.read(|players| players["Kitchen"].delay()),
            150
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
