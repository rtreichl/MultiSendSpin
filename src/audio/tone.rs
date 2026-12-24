//! The test tone that helps to find out which output is which.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const RATE: u32 = 44_100;

/// Plays on one named channel, or on all channels of a stereo stream.
pub async fn play(
    sink: &str,
    frequency: u32,
    millis: u32,
    channel: Option<&str>,
) -> Result<(), String> {
    let map = channel.unwrap_or("front-left,front-right");
    let channels = map.split(',').count();
    let samples = tone(frequency, millis);
    let bytes: Vec<u8> = samples
        .iter()
        .flat_map(|sample| std::iter::repeat_n(sample.to_le_bytes(), channels))
        .flatten()
        .collect();
    let mut child = Command::new("pacat")
        .args(["--playback", "--format=s16le", &format!("--rate={RATE}")])
        .args([
            format!("--channels={channels}"),
            format!("--channel-map={map}"),
        ])
        // Without remixing, a single channel stays on its own speaker.
        .args(channel.map(|_| "--no-remix"))
        .arg(format!("--device={sink}"))
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("pacat could not be started: {error}"))?;
    let mut input = child.stdin.take().expect("piped");
    let playing = async {
        // A refused stream closes the pipe; the exit status below tells why.
        let _ = input.write_all(&bytes).await;
        drop(input);
        child.wait_with_output().await
    };
    match tokio::time::timeout(Duration::from_millis(u64::from(millis) + 5000), playing).await {
        Err(_) => Err("the test tone did not finish".into()),
        Ok(Err(error)) => Err(error.to_string()),
        Ok(Ok(output)) if output.status.success() => Ok(()),
        Ok(Ok(output)) => Err(String::from_utf8_lossy(&output.stderr).trim().into()),
    }
}

/// A sine at 40 % level, faded in and out to avoid clicks.
fn tone(frequency: u32, millis: u32) -> Vec<i16> {
    let count = (u64::from(RATE) * u64::from(millis) / 1000) as usize;
    let fade = (count / 10).min(RATE as usize / 20).max(1);
    (0..count)
        .map(|i| {
            let phase = std::f64::consts::TAU * f64::from(frequency) * i as f64 / f64::from(RATE);
            let envelope = (i.min(count - 1 - i) as f64 / fade as f64).min(1.0);
            (phase.sin() * envelope * 0.4 * f64::from(i16::MAX)) as i16
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn tone_is_quiet_at_both_ends() {
        let tone = super::tone(1000, 100);
        assert_eq!(tone.len(), 4410);
        assert_eq!((tone[0], tone[4409]), (0, 0));
        let peak = tone
            .iter()
            .map(|sample| sample.unsigned_abs())
            .max()
            .unwrap();
        assert!((12_000..=13_200).contains(&peak));
    }
}
