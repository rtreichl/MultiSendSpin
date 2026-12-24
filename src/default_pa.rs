//! Takes over zones that were set up by hand in PulseAudio's own start script.

use std::path::Path;

use regex::Regex;

use crate::config::{ChannelMapping, SinkConfig, SinkType};

pub const FILE: &str = "/etc/pulse/default.pa";
const MARK: &str = "# [MRA-IMPORTED] ";

pub struct Found {
    /// First and last line, counted from 1.
    pub lines: (usize, usize),
    pub text: String,
    pub sink: SinkConfig,
}

pub fn scan(text: &str) -> Vec<Found> {
    let pattern = Regex::new(r"(?i)^\s*load-module\s+module-(combine|remap)-sink\s+(.*)$").unwrap();
    let mut found = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((first, line)) = lines.next() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let (mut last, mut full) = (first, line.to_string());
        while full.trim_end().ends_with('\\') {
            let Some((number, next)) = lines.next() else {
                break;
            };
            full = format!("{} {}", full.trim_end().trim_end_matches('\\'), next.trim());
            last = number;
        }
        let Some(sink) = pattern.captures(&full).and_then(|m| parse(&m[1], &m[2])) else {
            continue;
        };
        found.push(Found {
            lines: (first + 1, last + 1),
            text: full,
            sink,
        });
    }
    found
}

fn parse(kind: &str, args: &str) -> Option<SinkConfig> {
    let pairs = Regex::new(r#"(\w+)=(?:"([^"]*)"|'([^']*)'|(\S+))"#).unwrap();
    let value = |name: &str| {
        let pair = pairs.captures_iter(args).find(|pair| &pair[1] == name)?;
        let value = pair.get(2).or(pair.get(3)).or(pair.get(4))?;
        Some(value.as_str().to_string())
    };
    let list = |name: &str| -> Vec<String> {
        let value = value(name).unwrap_or_default();
        let parts = value.split(',').map(|part| part.trim().to_string());
        parts.filter(|part| !part.is_empty()).collect()
    };
    let description = value("sink_properties").and_then(|properties| {
        let pattern =
            Regex::new(r#"device\.description=(?:'([^']*)'|"([^"]*)"|"?([^"]+)"?)"#).unwrap();
        let found = pattern.captures(&properties)?;
        let text = found.get(1).or(found.get(2)).or(found.get(3))?;
        Some(text.as_str().to_string())
    });
    let combine = kind.eq_ignore_ascii_case("combine");
    let outputs = list("channel_map");
    let masters = list("master_channel_map");
    let masters = if masters.is_empty() {
        outputs.clone()
    } else {
        masters
    };
    // PulseAudio mixes unless told otherwise.
    let remix = !value("remix").is_some_and(|remix| {
        matches!(
            remix.to_lowercase().as_str(),
            "no" | "false" | "0" | "n" | "f" | "off"
        )
    });
    Some(SinkConfig {
        name: value("sink_name")?,
        kind: if combine {
            SinkType::Combine
        } else {
            SinkType::Remap
        },
        description,
        slaves: combine.then(|| list("slaves")),
        master_sink: value("master").filter(|_| !combine),
        channels: value("channels")
            .and_then(|channels| channels.parse().ok())
            .unwrap_or(if outputs.is_empty() {
                2
            } else {
                outputs.len() as u8
            }),
        channel_mappings: (!combine).then(|| {
            let pairs = outputs.into_iter().zip(masters);
            pairs
                .map(|(output_channel, master_channel)| ChannelMapping {
                    output_channel,
                    master_channel,
                })
                .collect()
        }),
        remix: !combine && remix,
        remix_explicit: (!combine && remix).then_some(true),
        ..SinkConfig::default()
    })
}

/// Turns the lines into comments, so PulseAudio does not load the zone a second time.
pub fn comment_out(file: &Path, (first, last): (usize, usize)) -> std::io::Result<()> {
    let text = std::fs::read_to_string(file)?;
    let backup = file.with_extension("pa.mra-backup");
    if !backup.exists() {
        std::fs::copy(file, backup)?;
    }
    let mut changed = String::with_capacity(text.len() + 64);
    for (number, line) in text.split_inclusive('\n').enumerate() {
        if (first..=last).contains(&(number + 1)) {
            changed += MARK;
        }
        changed += line;
    }
    std::fs::write(file, changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_and_comments_out() {
        let text = "# load-module module-remap-sink sink_name=no\n\
            load-module module-remap-sink sink_name=kitchen master=card \\\n\
            \x20 channels=2 channel_map=front-left,front-right \\\n\
            \x20 master_channel_map=rear-left,rear-right remix=no sink_properties=\"device.description='Küche Süd'\"\n\
            load-module module-null-sink sink_name=x\n\
            load-module module-combine-sink sink_name=all slaves=a,b\n";
        let found = scan(text);
        assert_eq!(found.len(), 2);
        let zone = &found[0].sink;
        assert_eq!(found[0].lines, (2, 4));
        assert_eq!(zone.description.as_deref(), Some("Küche Süd"));
        assert_eq!((zone.channels, zone.remix), (2, false));
        assert_eq!(
            zone.channel_mappings.as_ref().unwrap()[1].master_channel,
            "rear-right"
        );
        assert_eq!(found[1].sink.inputs(), ["a", "b"]);

        let file = std::env::temp_dir().join(format!("mss-{}.pa", std::process::id()));
        std::fs::write(&file, text).unwrap();
        comment_out(&file, found[0].lines).unwrap();
        let left = scan(&std::fs::read_to_string(&file).unwrap());
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].lines, (6, 6));
        assert_eq!(
            std::fs::read_to_string(file.with_extension("pa.mra-backup")).unwrap(),
            text
        );
        std::fs::remove_file(file.with_extension("pa.mra-backup")).unwrap();
        std::fs::remove_file(file).unwrap();
    }
}
