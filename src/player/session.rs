//! One Sendspin connection playing on one PulseAudio sink.

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait};
use parking_lot::Mutex;
use sendspin::audio::decode::{Decoder, StreamDecoder};
use sendspin::audio::{
    AudioBuffer, AudioFormat, CommitRejected, InstallRejected, PlayerEvent, PlayerSession,
    SyncedPlayer, SyncedPlayerConfig,
};
use sendspin::protocol::messages::{
    AudioFormatSpec, PlayerState, PlayerStateCommand, PlayerV1Support, StreamPlayerConfig,
};
use sendspin::sync::ClockSync;
use sendspin::{FileStore, ProtocolClientBuilder};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

pub struct Settings {
    pub name: String,
    pub server: String,
    pub sink: String,
    /// Holds the key that gives the player its identity in Music Assistant.
    pub data_dir: PathBuf,
    pub format: AudioFormatSpec,
    /// 0 to 100.
    pub volume: u8,
}

/// Connects and plays until the server closes the connection.
pub async fn run(settings: Settings) -> Result<()> {
    std::fs::create_dir_all(&settings.data_dir)?;
    let client = ProtocolClientBuilder::builder()
        .persistence(Arc::new(FileStore::new(&settings.data_dir)))
        .unpaired_access(true)
        .name(settings.name.clone())
        .player_v1_support(PlayerV1Support {
            buffer_capacity: buffer_capacity(&settings.format),
            supported_formats: vec![settings.format],
            supported_commands: vec!["volume".into(), "mute".into()],
        })
        .initial_player_state(PlayerState {
            volume: Some(settings.volume),
            muted: Some(false),
            output_delay_ms: 0,
            required_lead_time_ms: 500,
            min_buffer_ms: 500,
            supported_commands: vec![
                PlayerStateCommand::Volume,
                PlayerStateCommand::Mute,
                PlayerStateCommand::SetOutputDelay,
            ],
            format: None,
        })
        .build()
        .connect(&settings.server)
        .await?;
    let conn = client.split();
    drop(conn.artwork);
    drop(conn.visualizer);
    drop(conn.messages);
    let mut session = conn.player.attach_empty();
    let mut output = Output {
        sink: settings.sink,
        clock: conn.clock_sync.clone(),
        player: None,
    };
    let result = play(&mut session, &mut output).await;
    session.shutdown().await;
    drop(output);
    drop(conn.guard);
    result
}

/// 30 seconds of uncompressed audio, the most Music Assistant sends ahead.
fn buffer_capacity(format: &AudioFormatSpec) -> u32 {
    30 * format.sample_rate * u32::from(format.channels) * u32::from(format.bit_depth) / 8
}

struct Output {
    sink: String,
    clock: Arc<Mutex<ClockSync>>,
    player: Option<SyncedPlayer>,
}

impl Output {
    fn open(&mut self, session: &mut PlayerSession, format: &AudioFormat) -> Result<()> {
        if let Err(error) = session.release_output() {
            tracing::warn!("{}: clearing the old output failed: {error}", self.sink);
        }
        self.player = None;
        let player = SyncedPlayer::new(
            format.clone(),
            self.clock.clone(),
            SyncedPlayerConfig {
                device: Some(find_sink(&self.sink)?),
                // PulseAudio queues two of these; its own default is far larger.
                buffer_size: Some(format.sample_rate / 10),
                ..SyncedPlayerConfig::new()
            },
        )?;
        match session
            .begin_output_install()
            .and_then(|permit| permit.install(player.control()))
        {
            Ok(()) => self.player = Some(player),
            // The next `recv` returns `None` and ends the loop.
            Err(InstallRejected::Closed) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
}

fn find_sink(name: &str) -> Result<cpal::Device> {
    cpal::host_from_id(cpal::HostId::PulseAudio)?
        .output_devices()?
        .find(|device| device.id().is_ok_and(|id| id.id() == name))
        .ok_or_else(|| format!("sink {name} not found").into())
}

async fn play(session: &mut PlayerSession, output: &mut Output) -> Result<()> {
    // Chunks received before a format change still need the old decoder.
    let mut decoder: Option<(StreamDecoder, StreamPlayerConfig)> = None;
    let mut stream_format: Option<AudioFormat> = None;
    while let Some(event) = session.recv().await {
        match event {
            PlayerEvent::Start(config) => {
                let format = StreamDecoder::new(&config)?.format().clone();
                let reusable = output.player.as_ref().is_some_and(|player| {
                    player.format().sample_rate == format.sample_rate
                        && player.format().channels == format.channels
                });
                if !reusable {
                    tokio::task::block_in_place(|| output.open(session, &format))?;
                }
                tracing::info!("{}: playing {format:?}", output.sink);
                stream_format = Some(format);
            }
            PlayerEvent::Audio(work) => {
                let Some(config) = work.format() else {
                    continue;
                };
                if decoder.as_ref().is_none_or(|(_, epoch)| epoch != config) {
                    decoder = Some((StreamDecoder::new(config)?, config.clone()));
                }
                let (state, _) = decoder.as_ref().expect("set above");
                let buffer = AudioBuffer {
                    timestamp: work.timestamp(),
                    samples: state.decode(work.data())?,
                    format: state.format().clone(),
                };
                // A failed device arrives as the next `OutputLost` event.
                if let Err(CommitRejected::Output(error)) = work.commit(buffer) {
                    tracing::warn!("{}: output rejected audio: {error}", output.sink);
                }
            }
            PlayerEvent::OutputLost(error) => {
                tracing::warn!("{}: output lost: {error}", output.sink);
                output.player = None;
                if let Some(format) = &stream_format {
                    tokio::task::block_in_place(|| output.open(session, format))?;
                }
            }
            // The library has already emptied the output queue.
            PlayerEvent::Clear => {}
            PlayerEvent::End => {
                session.release_output()?;
                output.player = None;
                decoder = None;
                stream_format = None;
            }
        }
    }
    Ok(())
}
