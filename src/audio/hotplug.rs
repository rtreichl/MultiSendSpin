//! Loads sound cards that are plugged in while a standalone container runs.
//!
//! PulseAudio learns about new cards from udev, which does not reach a container.
//! The entrypoint therefore loads the cards itself, but only once at the start.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

use super::pactl;

const INTERVAL: Duration = Duration::from_secs(2);
/// A new card is not usable at once, and some cards have no profile that works.
const ATTEMPTS: u32 = 5;

/// Card number and the inode of its sysfs folder, which is a new one after every plugging.
type Card = (u32, u64);

pub async fn run() {
    // How often loading failed. Cards that are done count as `ATTEMPTS`.
    let mut tried = HashMap::<Card, u32>::new();
    loop {
        let present = cards(Path::new("/sys/class/sound"), Path::new("/dev/snd"));
        tried.retain(|card, _| present.contains(card));
        let open: Vec<_> = present
            .into_iter()
            .filter(|card| tried.get(card).is_none_or(|count| *count < ATTEMPTS))
            .collect();
        if !open.is_empty() {
            if let Ok(modules) = pactl::run(&["list", "short", "modules"]).await {
                for card in open {
                    let count = tried.entry(card).or_default();
                    if is_loaded(&modules, card.0) {
                        *count = ATTEMPTS;
                        continue;
                    }
                    let number = card.0;
                    let id = format!("device_id={number}");
                    // The same name as in the entrypoint, so the sink gets its old name back.
                    let name = format!("name=alsa_card_{number}");
                    match pactl::run(&["load-module", "module-alsa-card", &id, &name]).await {
                        Ok(_) => {
                            *count = ATTEMPTS;
                            tracing::info!("Sound card {number} was plugged in");
                        }
                        Err(error) => {
                            *count += 1;
                            if *count == ATTEMPTS {
                                tracing::warn!("Sound card {number} cannot be used: {error}");
                            }
                        }
                    }
                }
            }
        }
        tokio::time::sleep(INTERVAL).await;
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

/// Whether PulseAudio already uses the card, as a whole or as a single `hw:` device.
fn is_loaded(modules: &str, card: u32) -> bool {
    let hw = format!("device=hw:{card},");
    modules.lines().any(|line| {
        line.split_whitespace().any(|word| {
            word.strip_prefix("device_id=")
                .is_some_and(|id| id.trim_matches('"') == card.to_string())
                || word.starts_with(&hw)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_loaded_cards() {
        let modules = "1\tmodule-udev-detect\ttsched=0\t\n\
            4\tmodule-alsa-card\tdevice_id=0 name=alsa_card_0\t\n\
            5\tmodule-alsa-card\tdevice_id=\"12\" name=\"usb\"\t\n\
            6\tmodule-alsa-sink\tdevice=hw:3,0 sink_name=x\t\n";
        let loaded: Vec<_> = (0..14).filter(|card| is_loaded(modules, *card)).collect();
        assert_eq!(loaded, [0, 3, 12]);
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
