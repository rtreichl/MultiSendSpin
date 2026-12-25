//! Records one PulseAudio source and tells when each block of audio was captured.

use std::ffi::CString;
use std::time::{Duration, Instant};

use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{ChannelMap, RecordStreamParams, SampleFormat, SampleSpec};
use pulseaudio::{Client, RecordStream};
use tokio::sync::mpsc;
use tokio::time::timeout;

pub const RATE: u32 = 48_000;
pub const CHANNELS: u8 = 2;
pub const BIT_DEPTH: u8 = 16;
const BYTES_PER_SECOND: u64 = RATE as u64 * CHANNELS as u64 * BIT_DEPTH as u64 / 8;
const CHUNK_TIME: Duration = Duration::from_millis(20);
const CHUNK: usize = BYTES_PER_SECOND as usize / 50;
/// Two seconds. What does not fit is lost, a late listener would only fall further behind.
const QUEUE: usize = 100;
/// Also how long a source that disappeared goes unnoticed, PulseAudio just stops sending.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);
/// The clock of a sound card drifts slowly, so its position is not asked for with every chunk.
const MEASURE_EVERY: u32 = 10;
/// A larger deviation is a gap in the recording, a smaller one is an inaccurate measurement.
const GAP_US: i64 = 20_000;

pub struct Chunk {
    pub captured: Instant,
    pub pcm: Vec<u8>,
}

/// `None` is the simulated input, which is silent.
pub struct Capture(Option<Recording>);

struct Recording {
    stream: RecordStream,
    /// Blocks and their position in the recording, in bytes.
    blocks: mpsc::Receiver<(u64, Vec<u8>)>,
    pending: Vec<u8>,
    /// Of the first pending byte.
    position: u64,
    opened: Instant,
    /// When the recording's first byte was captured, relative to `opened`.
    start_us: Option<i64>,
    chunks: u32,
}

impl Capture {
    pub fn simulated() -> Self {
        Self(None)
    }

    /// Records exactly this source. When it disappears, the recording ends; PulseAudio
    /// must not continue with another one, which could be a microphone.
    pub async fn open(source: &str) -> Result<Self, String> {
        let source_name = CString::new(source).map_err(|error| error.to_string())?;
        let params = RecordStreamParams {
            sample_spec: SampleSpec {
                format: SampleFormat::S16Le,
                channels: CHANNELS,
                sample_rate: RATE,
            },
            channel_map: ChannelMap::stereo(),
            source_name: Some(source_name),
            buffer_attr: BufferAttr {
                max_length: 5 * CHUNK as u32,
                fragment_size: CHUNK as u32,
                ..BufferAttr::default()
            },
            flags: StreamFlags {
                no_move: true,
                adjust_latency: true,
                ..StreamFlags::default()
            },
            ..RecordStreamParams::default()
        };
        let (sender, blocks) = mpsc::channel(QUEUE);
        let mut position = 0;
        let on_audio = move |block: &[u8]| {
            let _ = sender.try_send((position, block.to_vec()));
            position += block.len() as u64;
        };
        let opened = Instant::now();
        let stream = async {
            let client = tokio::task::spawn_blocking(|| Client::from_env(c"MultiSendSpin"))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?;
            let stream = client.create_record_stream(params, on_audio).await;
            stream.map_err(|error| error.to_string())
        };
        let stream = timeout(ANSWER_TIMEOUT, stream)
            .await
            .map_err(|_| "PulseAudio does not answer")??;
        Ok(Self(Some(Recording {
            stream,
            blocks,
            pending: Vec::new(),
            position: 0,
            opened,
            start_us: None,
            chunks: 0,
        })))
    }

    /// The next 20 ms. Nothing is lost when the caller stops waiting.
    pub async fn next(&mut self) -> Result<Chunk, String> {
        let Some(recording) = &mut self.0 else {
            tokio::time::sleep(CHUNK_TIME).await;
            return Ok(Chunk {
                captured: Instant::now() - CHUNK_TIME,
                pcm: vec![0; CHUNK],
            });
        };
        recording.next().await
    }
}

impl Recording {
    async fn next(&mut self) -> Result<Chunk, String> {
        while self.pending.len() < CHUNK {
            let (position, block) = timeout(ANSWER_TIMEOUT, self.blocks.recv())
                .await
                .map_err(|_| "the input delivers no audio")?
                .ok_or("the connection to PulseAudio ended")?;
            if position != self.position + self.pending.len() as u64 {
                self.pending.clear();
                self.position = position;
            }
            self.pending.extend(block);
        }
        let start_us = match self.start_us {
            Some(start_us) if !self.chunks.is_multiple_of(MEASURE_EVERY) => start_us,
            known => follow(known, self.measure().await?),
        };
        self.start_us = Some(start_us);
        self.chunks = self.chunks.wrapping_add(1);
        let captured_us = start_us + duration_us(self.position);
        self.position += CHUNK as u64;
        Ok(Chunk {
            captured: if captured_us < 0 {
                self.opened - Duration::from_micros(captured_us.unsigned_abs())
            } else {
                self.opened + Duration::from_micros(captured_us.unsigned_abs())
            },
            pcm: self.pending.drain(..CHUNK).collect(),
        })
    }

    /// When the first byte was captured, relative to `opened`.
    async fn measure(&self) -> Result<i64, String> {
        let asked = self.opened.elapsed();
        let timing = timeout(ANSWER_TIMEOUT, self.stream.timing_info())
            .await
            .map_err(|_| "PulseAudio does not answer")?
            .map_err(|error| error.to_string())?;
        let now = (asked + self.opened.elapsed()) / 2;
        // The next byte that PulseAudio writes is as old as the latency of the source.
        let written = u64::try_from(timing.write_offset).unwrap_or(0);
        Ok(now.as_micros() as i64 - timing.source_usec as i64 - duration_us(written))
    }
}

fn duration_us(bytes: u64) -> i64 {
    (bytes * 1_000_000 / BYTES_PER_SECOND) as i64
}

/// Smooths the measurements, because the server expects evenly spaced chunks.
fn follow(known: Option<i64>, measured: i64) -> i64 {
    match known {
        Some(known) if (measured - known).abs() <= GAP_US => known + (measured - known) / 8,
        _ => measured,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_capture_time_is_smoothed_but_follows_gaps() {
        assert_eq!(follow(None, 700), 700);
        assert_eq!(follow(Some(1000), 1800), 1100);
        assert_eq!(follow(Some(1000), 200), 900);
        assert_eq!(follow(Some(1000), 50_000), 50_000);
    }
}
