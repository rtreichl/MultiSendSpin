//! Talks to PulseAudio through `pactl`.
//!
//! The text output is parsed because `pactl -f json` 17.0 replaces every
//! description with a non-ASCII character by "(null)".

use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Notify;

use crate::cards::{Card, Profile};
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

/// Signals `changed` whenever a sink or a card appears or disappears. Returns when the connection ends.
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
        // A card whose profile is "off" has no sink.
        let relevant = line.contains(" on sink #") || line.contains(" on card #");
        if relevant && !line.contains("'change'") {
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

/// Something that can be recorded.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Source {
    pub id: String,
    pub description: String,
    #[serde(skip)]
    pub identifiers: Option<Identifiers>,
}

pub async fn inputs() -> Result<Vec<Source>, String> {
    Ok(parse_inputs(&run(&["list", "sources"]).await?))
}

/// Leaves out the monitors, which only repeat what an output plays.
fn parse_inputs(text: &str) -> Vec<Source> {
    let mut inputs = Vec::new();
    for block in text.split("Source #").skip(1) {
        let Some(id) = field(block, "Name") else {
            continue;
        };
        let monitor = id.to_lowercase().ends_with(".monitor")
            || property(block, "device.class").as_deref() == Some("monitor")
            || field(block, "Monitor of Sink").is_some_and(|sink| sink != "n/a");
        if !monitor {
            let description = field(block, "Description").unwrap_or_else(|| id.clone());
            inputs.push(Source {
                id,
                description,
                identifiers: identifiers(block),
            });
        }
    }
    inputs
}

/// A top-level field of a block, indented by exactly one tab.
fn field(block: &str, name: &str) -> Option<String> {
    block.lines().find_map(|line| {
        line.strip_prefix('\t')?
            .strip_prefix(name)?
            .strip_prefix(": ")
            .map(|value| value.trim().to_string())
    })
}

fn property(block: &str, name: &str) -> Option<String> {
    block.lines().find_map(|line| {
        let value = line
            .trim_start()
            .strip_prefix(name)?
            .strip_prefix(" = \"")?;
        Some(value.strip_suffix('"')?.to_string()).filter(|value| !value.is_empty())
    })
}

fn number(block: &str) -> u32 {
    let first = block.lines().next().unwrap_or_default();
    first.trim().parse().unwrap_or(0)
}

fn identifiers(block: &str) -> Option<Identifiers> {
    let property = |name| property(block, name);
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
    Some(identifiers).filter(|ids| *ids != Identifiers::default())
}

pub async fn cards() -> Result<Vec<Card>, String> {
    Ok(parse_cards(&run(&["list", "cards"]).await?))
}

fn parse_cards(text: &str) -> Vec<Card> {
    let blocks = text.split("Card #").skip(1);
    blocks
        .filter_map(|block| {
            let pulse_index = number(block);
            let profiles = block
                .lines()
                .skip_while(|line| *line != "\tProfiles:")
                .skip(1)
                .take_while(|line| line.starts_with("\t\t"))
                .filter_map(parse_profile)
                .collect();
            Some(Card {
                // The number of the sound card like in the list of outputs, not the one of PulseAudio.
                index: property(block, "alsa.card")
                    .and_then(|card| card.parse().ok())
                    .unwrap_or(pulse_index),
                pulse_index,
                name: field(block, "Name")?,
                driver: field(block, "Driver").unwrap_or_default(),
                description: property(block, "device.description"),
                profiles,
                active_profile: field(block, "Active Profile").unwrap_or_default(),
                identifiers: identifiers(block),
                owner_module: field(block, "Owner Module").and_then(|id| id.parse().ok()),
            })
        })
        .collect()
}

/// `output:analog-stereo: Analog Stereo Output (sinks: 1, sources: 0, priority: 6500, available: yes)`
fn parse_profile(line: &str) -> Option<Profile> {
    let (name, rest) = line.trim().split_once(": ")?;
    let (description, facts) = rest.rsplit_once(" (")?;
    let fact = |name: &str| {
        let mut facts = facts.trim_end_matches(')').split(", ");
        facts.find_map(|fact| fact.strip_prefix(name)?.strip_prefix(": "))
    };
    let count = |name| fact(name).and_then(|value| value.parse().ok()).unwrap_or(0);
    Some(Profile {
        name: name.into(),
        description: description.into(),
        sinks: count("sinks"),
        sources: count("sources"),
        priority: count("priority"),
        is_available: fact("available") != Some("no"),
    })
}

/// A loaded module: its number, name and arguments.
pub struct Module {
    pub index: u32,
    pub name: String,
    pub args: String,
}

pub async fn modules() -> Result<Vec<Module>, String> {
    let text = run(&["list", "short", "modules"]).await?;
    Ok(text
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            Some(Module {
                index: parts.next()?.parse().ok()?,
                name: parts.next()?.into(),
                args: parts.next().unwrap_or_default().trim().into(),
            })
        })
        .collect())
}

/// Suspends and resumes the outputs of sound cards once. Some cards accept audio
/// but stay silent until that is done.
pub async fn cycle_outputs() -> Result<(), String> {
    for line in run(&["list", "short", "sinks"]).await?.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        let [_, sink, "module-alsa-card.c", _, state] = parts[..] else {
            continue;
        };
        if state == "SUSPENDED" {
            continue;
        }
        let suspended = run(&["suspend-sink", sink, "1"]).await;
        let mut resumed = Err(String::new());
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            resumed = run(&["suspend-sink", sink, "0"]).await;
            if resumed.is_ok() {
                break;
            }
        }
        if let Err(error) = suspended.and(resumed) {
            tracing::warn!("{sink} may be silent: {error}");
        }
    }
    Ok(())
}

fn parse_sinks(text: &str, default: &str) -> Vec<Device> {
    let mut sinks = Vec::new();
    for block in text.split("Sink #").skip(1) {
        let field = |name| field(block, name);
        let property = |name| property(block, name);
        let Some(id) = field("Name") else { continue };
        let spec = field("Sample Specification").unwrap_or_default();
        let mut spec = spec.split_whitespace();
        let sample_format = spec.next().map(String::from);
        let channels = spec.next().and_then(|v| v.strip_suffix("ch")?.parse().ok());
        let rate = spec.next().and_then(|v| v.strip_suffix("Hz")?.parse().ok());
        sinks.push(Device {
            index: number(block),
            name: field("Description").unwrap_or_else(|| id.clone()),
            max_channels: channels.unwrap_or(2),
            default_sample_rate: rate.unwrap_or(48_000),
            is_default: id == default,
            identifiers: identifiers(block),
            owner_module: field("Owner Module").and_then(|id| id.parse().ok()),
            muted: field("Mute").as_deref() == Some("yes"),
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

    /// From a Raspberry Pi with a USB card, shortened.
    #[test]
    fn reads_cards() {
        let text = "Card #1
\tName: alsa_card.alsa_card_2
\tDriver: module-alsa-card.c
\tOwner Module: 6
\tProperties:
\t\talsa.card = \"2\"
\t\tdevice.bus_path = \"/devices/usb3/3-1/3-1:1.0/sound/card2\"
\t\tdevice.description = \"ICUSBAUDIO7D\"
\tProfiles:
\t\toutput:analog-stereo+input:iec958-stereo: Analog Stereo Output + Digital Stereo (IEC958) Input (sinks: 1, sources: 1, priority: 6555, available: yes)
\t\toutput:analog-surround-71: Analog Surround 7.1 Output (sinks: 1, sources: 0, priority: 1200, available: no)
\t\toff: Off (sinks: 0, sources: 0, priority: 0, available: yes)
\tActive Profile: output:analog-stereo+input:iec958-stereo
\tPorts:
\t\tanalog-output-speaker: Speakers (type: Speaker, priority: 10000, latency offset: 0 usec, availability unknown)
";
        let cards = parse_cards(text);
        assert_eq!(cards.len(), 1);
        let card = &cards[0];
        assert_eq!(
            (card.index, card.pulse_index, card.owner_module),
            (2, 1, Some(6))
        );
        assert_eq!(card.description.as_deref(), Some("ICUSBAUDIO7D"));
        assert_eq!(
            card.active_profile,
            "output:analog-stereo+input:iec958-stereo"
        );
        assert_eq!(card.profiles.len(), 3);
        assert_eq!(
            card.profiles[0].description,
            "Analog Stereo Output + Digital Stereo (IEC958) Input"
        );
        assert_eq!(
            (card.profiles[0].sources, card.profiles[0].priority),
            (1, 6555)
        );
        assert!(card.profiles[0].is_available && !card.profiles[1].is_available);
    }

    #[test]
    fn monitors_are_no_inputs() {
        let source = |name: &str, sink: &str, class: &str| {
            format!(
                "Source #1\n\tState: RUNNING\n\tName: {name}\n\tDescription: Küche {name}\n\
                 \tMonitor of Sink: {sink}\n\tProperties:\n\t\tdevice.class = \"{class}\"\n\t\tdevice.bus_path = \"usb-3\"\n"
            )
        };
        let text = [
            source("alsa_input.usb", "n/a", "sound"),
            source("room.monitor", "n/a", "sound"),
            source("renamed", "room", "sound"),
            source("other", "n/a", "monitor"),
        ]
        .join("\n");
        let expected = Source {
            id: "alsa_input.usb".into(),
            description: "Küche alsa_input.usb".into(),
            identifiers: Some(Identifiers {
                bus_path: Some("usb-3".into()),
                ..Identifiers::default()
            }),
        };
        assert_eq!(parse_inputs(&text), [expected]);
    }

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
