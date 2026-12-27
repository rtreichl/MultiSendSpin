//! Loads sound cards that are plugged in while a standalone container runs.
//!
//! PulseAudio learns about new cards from udev, which does not reach a container.
//! The entrypoint therefore loads the cards itself, but only once at the start.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

use super::pactl::{self, Module};

const INTERVAL: Duration = Duration::from_secs(2);
/// A new card is not usable at once, and some cards have no profile that works.
const ATTEMPTS: u32 = 5;

/// Card number and the inode of its sysfs folder, which is a new one after every plugging.
type Card = (u32, u64);

#[derive(Default)]
struct Attempts {
    profile: u32,
    playback: HashMap<u32, u32>,
}

pub async fn run() {
    let dev = Path::new("/dev/snd");
    let mut tried = HashMap::<Card, Attempts>::new();
    loop {
        let present = cards(Path::new("/sys/class/sound"), dev);
        tried.retain(|card, _| present.contains(card));
        if !present.is_empty() {
            if let Ok(modules) = pactl::modules().await {
                for card in present {
                    recover(
                        card.0,
                        dev,
                        &modules,
                        tried.entry(card).or_default(),
                        pactl::run,
                    )
                    .await;
                }
            }
        }
        tokio::time::sleep(INTERVAL).await;
    }
}

async fn recover(
    card: u32,
    dev: &Path,
    modules: &[Module],
    tried: &mut Attempts,
    mut run: impl AsyncFnMut(&[&str]) -> Result<String, String>,
) {
    let card_id = card.to_string();
    if modules.iter().any(|module| {
        module.name == "module-alsa-card" && argument(module, "device_id=") == Some(&card_id)
    }) {
        *tried = Attempts::default();
        return;
    }
    let pcm_prefix = format!("hw:{card},");
    let loaded: Vec<u32> = modules
        .iter()
        .filter(|module| module.name == "module-alsa-sink")
        .filter_map(|module| {
            argument(module, "device=")?
                .strip_prefix(&pcm_prefix)?
                .parse()
                .ok()
        })
        .collect();
    if loaded.is_empty() && tried.profile < ATTEMPTS {
        let id = format!("device_id={card}");
        let name = format!("name=alsa_card_{card}");
        match run(&["load-module", "module-alsa-card", &id, &name]).await {
            Ok(_) => {
                tracing::info!("Sound card {card} was plugged in");
                return;
            }
            Err(error) => {
                tried.profile += 1;
                if tried.profile < ATTEMPTS {
                    return;
                }
                tracing::warn!("Sound card {card} has no usable profile: {error}");
            }
        }
    }
    // Same playback endpoints, names, rates and timer scheduling as the Docker entrypoint.
    let prefix = format!("pcmC{card}D");
    let mut files: Vec<_> = std::fs::read_dir(dev)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    // The first one becomes the default output, there it is the first name.
    files.sort();
    let playback = files.iter().filter_map(|file| {
        let number = file.strip_prefix(&prefix)?.strip_suffix('p')?;
        number.parse::<u32>().ok()
    });
    for pcm in playback {
        if loaded.contains(&pcm) {
            tried.playback.remove(&pcm);
            continue;
        }
        let failures = tried.playback.entry(pcm).or_default();
        if *failures >= ATTEMPTS {
            continue;
        }
        let device = format!("device=hw:{card},{pcm}");
        let name = format!("sink_name=alsa_output_hw_{card}_{pcm}");
        let mut result = Ok(String::new());
        for rate in ["rate=192000", "rate=96000", "rate=48000"] {
            result = run(&[
                "load-module",
                "module-alsa-sink",
                &device,
                &name,
                rate,
                "tsched=0",
            ])
            .await;
            if result.is_ok() {
                tracing::info!("Sound card {card} playback device {pcm} was plugged in");
                break;
            }
        }
        if let Err(error) = result {
            *failures += 1;
            if *failures == ATTEMPTS {
                tracing::warn!("Sound card {card} playback device {pcm} cannot be used: {error}");
            }
        }
    }
}

/// The cards that exist and that this container may open. Old device files can outlive a card.
fn cards(sys: &Path, dev: &Path) -> Vec<Card> {
    let Ok(entries) = std::fs::read_dir(sys) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let number = entry
                .file_name()
                .to_str()?
                .strip_prefix("card")?
                .parse()
                .ok()?;
            dev.join(format!("controlC{number}"))
                .exists()
                .then_some(())?;
            Some((number, std::fs::metadata(entry.path()).ok()?.ino()))
        })
        .collect()
}

fn argument<'a>(module: &'a Module, prefix: &str) -> Option<&'a str> {
    module
        .args
        .split_whitespace()
        .find_map(|arg| arg.strip_prefix(prefix))
        .map(|arg| arg.trim_matches('"'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replug_falls_back_to_direct_playback_sinks() {
        let dev = std::env::temp_dir().join(format!("mss-direct-playback-{}", std::process::id()));
        std::fs::create_dir_all(&dev).unwrap();
        for file in [
            "pcmC3D2p",
            "pcmC3D0p",
            "pcmC3D1p",
            "pcmC3D10p",
            "pcmC3D1c",
            "pcmC30D0p",
        ] {
            std::fs::write(dev.join(file), "").unwrap();
        }
        let mut tried = Attempts {
            profile: ATTEMPTS - 1,
            ..Attempts::default()
        };
        let mut calls = Vec::new();
        recover(3, &dev, &[], &mut tried, async |args| {
            calls.push(args.join(" "));
            if args.contains(&"rate=96000") {
                Ok("12".into())
            } else {
                Err("unavailable".into())
            }
        })
        .await;
        assert_eq!(
            calls.remove(0),
            "load-module module-alsa-card device_id=3 name=alsa_card_3"
        );
        // The same order as the names of the files, like in the entrypoint.
        let expected = [0, 10, 1, 2].into_iter().flat_map(|pcm| [192000, 96000].map(move |rate| {
            format!("load-module module-alsa-sink device=hw:3,{pcm} sink_name=alsa_output_hw_3_{pcm} rate={rate} tsched=0")
        })).collect::<Vec<_>>();
        assert_eq!(calls, expected);

        let modules = [Module {
            index: 12,
            name: "module-alsa-sink".into(),
            args: "device=\"hw:3,0\" sink_name=alsa_output_hw_3_0".into(),
        }];
        let mut added = Vec::new();
        recover(3, &dev, &modules, &mut tried, async |args| {
            added.push(args[2].to_string());
            Ok("13".into())
        })
        .await;
        assert_eq!(added, ["device=hw:3,10", "device=hw:3,1", "device=hw:3,2"]);
        std::fs::remove_dir_all(dev).unwrap();
    }

    #[test]
    fn a_plugged_card_is_new_again() {
        let root = std::env::temp_dir().join(format!("mss-hotplug-{}", std::process::id()));
        let (sys, dev) = (root.join("sys"), root.join("dev"));
        for folder in ["sys/card2", "sys/card3", "sys/pcmC2D0p", "dev"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        // Card 3 is not passed to the container, card 9 is gone.
        std::fs::write(dev.join("controlC2"), "").unwrap();
        std::fs::write(dev.join("controlC9"), "").unwrap();
        let before = cards(&sys, &dev);
        assert_eq!(before.iter().map(|card| card.0).collect::<Vec<_>>(), [2]);
        std::fs::rename(sys.join("card2"), root.join("unplugged")).unwrap();
        assert!(cards(&sys, &dev).is_empty());
        std::fs::create_dir(sys.join("card2")).unwrap();
        let after = cards(&sys, &dev);
        assert_eq!(after[0].0, 2);
        assert_ne!(after, before);
        std::fs::remove_dir_all(root).unwrap();
    }
}
