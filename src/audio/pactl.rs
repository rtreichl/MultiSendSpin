//! Talks to PulseAudio through `pactl`.
//!
//! The text output is parsed because `pactl -f json` 17.0 replaces every
//! description with a non-ASCII character by "(null)".

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Notify;

use crate::devices::{Device, Identifiers};

const TIMEOUT: Duration = Duration::from_secs(10);

pub async fn run(args: &[&str]) -> Result<String, String> {
    let output = Command::new("pactl")
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(TIMEOUT, output).await {
        Err(_) => Err(format!("pactl {} did not answer", args[0])),
        Ok(Err(error)) => Err(format!("pactl could not be started: {error}")),
        Ok(Ok(output)) if !output.status.success() => Err(format!(
            "pactl {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Ok(Ok(output)) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
    }
}

/// Signals `changed` whenever a sink appears or disappears. Returns when the connection ends.
pub async fn watch_sinks(changed: &Notify) -> Result<(), String> {
    let mut child = Command::new("pactl")
        .arg("subscribe")
        .env("LC_ALL", "C.UTF-8")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("pactl could not be started: {error}"))?;
    changed.notify_one();
    let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.contains(" on sink #") && !line.contains("'change'") {
            changed.notify_one();
        }
    }
    Err("the connection to PulseAudio ended".into())
}

pub async fn sinks() -> Result<Vec<Device>, String> {
    let info = run(&["info"]).await?;
    let default = info
        .lines()
        .find_map(|line| line.strip_prefix("Default Sink: "))
        .unwrap_or_default()
        .to_string();
    Ok(parse_sinks(&run(&["list", "sinks"]).await?, &default))
}

fn parse_sinks(text: &str, default: &str) -> Vec<Device> {
    let mut sinks = Vec::new();
    for block in text.split("Sink #").skip(1) {
        // Only top-level fields, indented by exactly one tab.
        let field = |name: &str| {
            block.lines().find_map(|line| {
                line.strip_prefix('\t')?
                    .strip_prefix(name)?
                    .strip_prefix(": ")
                    .map(|value| value.trim().to_string())
            })
        };
        let property = |name: &str| {
            block.lines().find_map(|line| {
                let value = line
                    .trim_start()
                    .strip_prefix(name)?
                    .strip_prefix(" = \"")?;
                Some(value.strip_suffix('"')?.to_string()).filter(|value| !value.is_empty())
            })
        };
        let Some(id) = field("Name") else { continue };
        let spec = field("Sample Specification").unwrap_or_default();
        let mut spec = spec.split_whitespace();
        let sample_format = spec.next().map(String::from);
        let channels = spec.next().and_then(|v| v.strip_suffix("ch")?.parse().ok());
        let rate = spec.next().and_then(|v| v.strip_suffix("Hz")?.parse().ok());
        let identifiers = Identifiers {
            serial: property("device.serial"),
            bus_path: property("device.bus_path"),
            vendor_id: property("device.vendor.id"),
            product_id: property("device.product.id"),
            alsa_long_card_name: property("alsa.long_card_name"),
            bluetooth_mac: property("api.bluez5.address")
                .or_else(|| property("device.string").filter(|value| is_mac(value))),
            bluetooth_codec: property("api.bluez5.codec").or_else(|| property("bluetooth.codec")),
        };
        sinks.push(Device {
            index: block
                .lines()
                .next()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0),
            name: field("Description").unwrap_or_else(|| id.clone()),
            max_channels: channels.unwrap_or(2),
            default_sample_rate: rate.unwrap_or(48_000),
            is_default: id == default,
            identifiers: Some(identifiers).filter(|ids| *ids != Identifiers::default()),
            channel_map: field("Channel Map").map(|map| map.split(',').map(String::from).collect()),
            bit_depth: sample_format.as_deref().and_then(bit_depth),
            sample_format,
            card_index: property("alsa.card")
                .or_else(|| property("device.card"))
                .and_then(|card| card.parse().ok()),
            id,
            ..Device::default()
        });
    }
    sinks
}

fn is_mac(text: &str) -> bool {
    text.len() == 17
        && text
            .split(':')
            .all(|part| part.len() == 2 && part.chars().all(|c| c.is_ascii_hexdigit()))
}

fn bit_depth(sample_format: &str) -> Option<u8> {
    match sample_format {
        format if format.starts_with("s16") => Some(16),
        format if format.starts_with("s24") => Some(24),
        format if format.starts_with("s32") || format.starts_with("float32") => Some(32),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_sinks() {
        let text = "Sink #3
\tState: SUSPENDED
\tName: alsa_output.usb-Schiit.analog-stereo
\tDescription: Küche Süd
\tDriver: module-alsa-card.c
\tSample Specification: s32le 2ch 96000Hz
\tChannel Map: front-left,front-right
\tProperties:
\t\talsa.card = \"2\"
\t\talsa.long_card_name = \"Schiit at usb-1\"
\t\tdevice.bus_path = \"pci-0000:00:14.0-usb-0:2:1.0\"
\t\tdevice.description = \"Name: not this one\"
\t\tdevice.serial = \"\"
\tFormats:
\t\tpcm

Sink #4
\tName: null
\tDescription: Null Output
\tSample Specification: float32le 8ch 48000Hz
\tProperties:
\t\tdevice.class = \"abstract\"
";
        let sinks = parse_sinks(text, "null");
        assert_eq!(sinks.len(), 2);
        assert_eq!(sinks[0].index, 3);
        assert_eq!(sinks[0].id, "alsa_output.usb-Schiit.analog-stereo");
        assert_eq!(sinks[0].name, "Küche Süd");
        assert_eq!(
            (sinks[0].default_sample_rate, sinks[0].bit_depth),
            (96_000, Some(32))
        );
        assert_eq!(sinks[0].card_index, Some(2));
        let ids = sinks[0].identifiers.as_ref().unwrap();
        assert_eq!(ids.serial, None);
        assert_eq!(
            ids.bus_path.as_deref(),
            Some("pci-0000:00:14.0-usb-0:2:1.0")
        );
        assert!(sinks[1].is_default && !sinks[0].is_default);
        assert_eq!(sinks[1].max_channels, 8);
        assert!(sinks[1].identifiers.is_none());
    }
}
