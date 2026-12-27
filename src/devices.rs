//! The audio outputs: who they are, what they can do and what the user set for them.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Notify};

use crate::app::App;
use crate::audio::formats::Capabilities;
use crate::audio::pactl;
use crate::cards;
use crate::config::{DeviceConfig, Devices as Saved, IdentifiersConfig};
use crate::error::{Error, Result};
use crate::sinks;

/// Leaves headroom on sound cards that clip at full volume.
const DEFAULT_HARDWARE_VOLUME: i32 = 80;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Identifiers {
    pub serial: Option<String>,
    pub bus_path: Option<String>,
    pub vendor_id: Option<String>,
    pub product_id: Option<String>,
    pub alsa_long_card_name: Option<String>,
    pub bluetooth_mac: Option<String>,
    pub bluetooth_codec: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Device {
    pub index: u32,
    /// The PulseAudio sink name.
    pub id: String,
    pub name: String,
    pub max_channels: u8,
    pub default_sample_rate: u32,
    pub default_low_latency_ms: u32,
    pub default_high_latency_ms: u32,
    pub is_default: bool,
    pub capabilities: Option<Capabilities>,
    pub identifiers: Option<Identifiers>,
    pub alias: Option<String>,
    pub hidden: bool,
    pub channel_map: Option<Vec<String>>,
    pub sample_format: Option<String>,
    pub card_index: Option<u32>,
    pub sink_type: Option<String>,
    pub capability_source: Option<String>,
    pub is_off_profile: bool,
    pub card_name: Option<String>,
    pub bit_depth: Option<u8>,
    /// The PulseAudio module that made the sink.
    #[serde(skip)]
    pub owner_module: Option<u32>,
    #[serde(skip)]
    pub muted: bool,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            index: 0,
            id: String::new(),
            name: String::new(),
            max_channels: 2,
            default_sample_rate: 48_000,
            default_low_latency_ms: 50,
            default_high_latency_ms: 200,
            is_default: false,
            capabilities: None,
            identifiers: None,
            alias: None,
            hidden: false,
            channel_map: None,
            sample_format: None,
            card_index: None,
            sink_type: None,
            capability_source: None,
            is_off_profile: false,
            card_name: None,
            bit_depth: None,
            owner_module: None,
            muted: false,
        }
    }
}

impl Identifiers {
    fn same_hardware(&self, other: &Self) -> bool {
        self.serial == other.serial
            && self.bus_path == other.bus_path
            && self.vendor_id == other.vendor_id
            && self.product_id == other.product_id
            && self.alsa_long_card_name == other.alsa_long_card_name
            && self.bluetooth_mac == other.bluetooth_mac
    }

    pub fn key(&self) -> Option<String> {
        match (
            &self.bus_path,
            &self.serial,
            &self.vendor_id,
            &self.product_id,
        ) {
            (Some(path), ..) => Some(format!("path_{}", sanitize(path))),
            (_, Some(serial), ..) => Some(format!("serial_{}", sanitize(serial))),
            (.., Some(vendor), Some(product)) => Some(format!("usb_{vendor}_{product}")),
            _ => None,
        }
    }
}

impl Device {
    pub fn same_output(&self, other: &Self) -> bool {
        self.id == other.id
            && self.index == other.index
            && match (&self.identifiers, &other.identifiers) {
                (Some(left), Some(right)) => left.same_hardware(right),
                (None, None) => true,
                _ => false,
            }
    }

    /// The key in devices.yaml. It stays the same when the sink gets a new name.
    pub fn key(&self) -> String {
        let ids = self.identifiers.as_ref();
        ids.and_then(Identifiers::key)
            .unwrap_or_else(|| format!("sink_{}", sanitize(&self.id)))
    }
}

pub fn sanitize(text: &str) -> String {
    text.to_lowercase().replace(['/', ':', '.', '-'], "_")
}

pub struct Devices {
    list: watch::Sender<Vec<Device>>,
    /// One refresh at a time, they change saved files.
    pub(crate) refreshing: tokio::sync::Mutex<()>,
}

impl Default for Devices {
    fn default() -> Self {
        Self {
            list: watch::channel(Vec::new()).0,
            refreshing: Default::default(),
        }
    }
}

impl Devices {
    pub fn subscribe(&self) -> watch::Receiver<Vec<Device>> {
        self.list.subscribe()
    }

    pub fn list(&self) -> Vec<Device> {
        self.list.borrow().clone()
    }

    /// Only the exact name counts, a similar one could be another room.
    pub fn get(&self, id: &str) -> Result<Device> {
        self.find(id)
            .ok_or_else(|| Error::not_found(format!("Device '{id}' not found")))
    }

    pub fn find(&self, id: &str) -> Option<Device> {
        self.list
            .borrow()
            .iter()
            .find(|device| device.id == id)
            .cloned()
    }

    /// How the user calls it.
    pub fn label(&self, id: &str) -> String {
        self.find(id)
            .map_or(id.into(), |device| device.alias.unwrap_or(device.name))
    }

    /// What a player with this setting would use; an empty setting means the default sink.
    pub fn for_player(&self, setting: &str) -> Option<Device> {
        if setting.is_empty() {
            self.list
                .borrow()
                .iter()
                .find(|device| device.is_default)
                .cloned()
        } else {
            self.find(setting)
        }
    }
}

/// Reads the sinks again and carries settings over to sinks that got a new name.
pub async fn refresh(app: &App) -> Result<Vec<Device>> {
    let _one_at_a_time = app.devices.refreshing.lock().await;
    let mut found = if app.env.mock {
        serde_json::from_str(include_str!("mock_devices.json")).expect("valid mock devices")
    } else {
        ready_sinks(app).await.map_err(Error::internal)?
    };
    make_keys_unique(&mut found);
    let before = app.devices.list();
    let differs = |found: &[Device]| {
        let known = |new: &Device| before.iter().any(|old| old.same_output(new));
        before.len() != found.len() || !found.iter().all(known)
    };
    let blocked = if differs(&found) {
        remember(app, &found)
    } else {
        HashSet::new()
    };
    sinks::load(app, &mut found, blocked)
        .await
        .map_err(Error::internal)?;
    make_keys_unique(&mut found);
    let outputs_changed = differs(&found);
    app.saved_devices.read(|saved| {
        for device in &mut found {
            if let Some(settings) = saved.get(&device.key()) {
                device.alias.clone_from(&settings.alias);
                device.hidden = settings.hidden;
            }
            if let Some(kind) = app.sinks.kind(&device.id) {
                device.sink_type = Some(format!("{kind:?}"));
                device.alias = device.alias.take().or(app.sinks.description(&device.id));
            }
            if device.capabilities.is_none() {
                let (capabilities, source) = capabilities(device);
                device.capabilities = Some(capabilities);
                device.capability_source = Some(source.into());
            }
        }
    });
    if outputs_changed {
        for device in &found {
            if !before.iter().any(|old| old.same_output(device)) {
                set_start_volume(app, device).await;
            }
        }
        let names: Vec<_> = found.iter().map(|device| device.id.as_str()).collect();
        tracing::info!(
            "Audio outputs: {}",
            if names.is_empty() {
                "none".into()
            } else {
                names.join(", ")
            }
        );
    }
    let list_changed = app.devices.list.send_if_modified(|list| {
        let modified = *list != found;
        list.clone_from(&found);
        modified
    });
    if list_changed {
        app.status.send("DeviceListChanged", &[]);
        app.players.changed();
    }
    Ok(found)
}

/// The sinks, after every card got its saved profile.
async fn ready_sinks(app: &App) -> std::result::Result<Vec<Device>, String> {
    let cards = cards::restore(app).await?;
    let found = pactl::sinks().await?;
    let is_ready = |sink: &Device| {
        sink.owner_module
            .is_none_or(|module| cards.contains(&module))
    };
    if found
        .iter()
        .all(|sink| sink.card_index.is_none() || is_ready(sink))
    {
        return Ok(found);
    }
    // A card was plugged in just now. Its first sink must not replace the one of its saved profile.
    cards::restore(app).await?;
    pactl::sinks().await
}

/// Sinks of one card share the bus path. All but the first get a key of their own.
fn make_keys_unique(devices: &mut [Device]) {
    let mut seen = std::collections::HashSet::new();
    for device in devices {
        if !seen.insert(device.key()) {
            let path = format!("sink:{}", device.id);
            device.identifiers.get_or_insert_default().bus_path = Some(path);
            seen.insert(device.key());
        }
    }
}

/// Updates devices.yaml and lets players follow their sound card.
fn remember(app: &App, found: &[Device]) -> HashSet<String> {
    let now = jiff::Timestamp::now().to_string();
    let (renamed, blocked) = match app
        .saved_devices
        .update(|saved| rematch(saved, found, &now))
    {
        Ok(renamed) => renamed,
        Err(error) => {
            tracing::error!("{error}");
            // The old names still own every saved assignment until the rematch is saved.
            return app.saved_devices.read(|saved| {
                found
                    .iter()
                    .filter(|device| {
                        let key = device.key();
                        saved.iter().any(|(owner, entry)| {
                            *owner != key && entry.last_known_sink_name.as_ref() == Some(&device.id)
                        })
                    })
                    .map(|device| device.id.clone())
                    .collect()
            });
        }
    };
    if renamed.is_empty() {
        return blocked;
    }
    app.triggers.rename_sinks(&renamed);
    app.sinks.rename(&renamed);
    let result = app.saved_players.update(|players| {
        for player in players.values_mut() {
            if let Some((old, new)) = renamed.iter().find(|(old, _)| *old == player.device) {
                tracing::info!(
                    "Player '{}' follows its device from {old} to {new}",
                    player.name
                );
                player.device.clone_from(new);
            }
        }
    });
    if let Err(error) = result {
        tracing::error!("{error}");
    }
    blocked
}

/// The place where a card is plugged in, without its number, which can change.
pub fn port(bus_path: Option<&String>) -> Option<&str> {
    bus_path?.split_once("/sound/card").map(|(port, _)| port)
}

/// Matches hardware before updating any names, so two outputs can exchange names in one refresh.
fn rematch(
    saved: &mut Saved,
    found: &[Device],
    now: &str,
) -> (Vec<(String, String)>, HashSet<String>) {
    let identified: Vec<_> = found
        .iter()
        .filter(|device| device.identifiers.is_some())
        .collect();
    let keys: HashSet<_> = identified.iter().map(|device| device.key()).collect();
    for device in &identified {
        let key = device.key();
        let serial = device
            .identifiers
            .as_ref()
            .and_then(|ids| ids.serial.clone());
        if !saved.contains_key(&key) {
            // The same device on another USB port, or on the same port with a new card number.
            // Cheap devices share serial numbers, so the match must be unique on both sides.
            let port = device
                .identifiers
                .as_ref()
                .and_then(|ids| port(ids.bus_path.as_ref()));
            let same = |other: Option<&String>, path: Option<&String>| match (&serial, other) {
                (Some(serial), Some(other)) => serial == other,
                (None, None) => port.is_some() && self::port(path) == port,
                _ => false,
            };
            let old: Vec<String> = saved
                .iter()
                .filter(|(key, entry)| {
                    !keys.contains(*key)
                        && entry
                            .identifiers
                            .as_ref()
                            .is_some_and(|ids| same(ids.serial.as_ref(), ids.bus_path.as_ref()))
                })
                .map(|(key, _)| key.clone())
                .collect();
            let present = found
                .iter()
                .filter_map(|other| other.identifiers.as_ref())
                .filter(|ids| same(ids.serial.as_ref(), ids.bus_path.as_ref()))
                .count();
            if let ([old], 1) = (old.as_slice(), present) {
                let entry = saved.remove(old).expect("key was just listed");
                saved.insert(key.clone(), entry);
            }
        }
    }

    // Keep an absent card's name reserved during a staggered replug. A chain of moves can only
    // go ahead once all the displaced outputs are present or its final name is free.
    let mut reserved: HashSet<_> = saved
        .iter()
        .filter(|(key, _)| !keys.contains(*key))
        .filter_map(|(_, entry)| entry.last_known_sink_name.clone())
        .collect();
    loop {
        let before = reserved.len();
        for device in &identified {
            if reserved.contains(&device.id) {
                if let Some(old) = saved
                    .get(&device.key())
                    .and_then(|entry| entry.last_known_sink_name.as_ref())
                {
                    reserved.insert(old.clone());
                }
            }
        }
        if reserved.len() == before {
            break;
        }
    }
    let blocked = found
        .iter()
        .filter(|device| reserved.contains(&device.id))
        .map(|device| device.id.clone())
        .collect();
    let mut renamed = Vec::new();
    for device in identified {
        if reserved.contains(&device.id) {
            continue;
        }
        let entry = saved.entry(device.key()).or_insert_with(|| DeviceConfig {
            first_seen: Some(now.into()),
            ..DeviceConfig::default()
        });
        if let Some(old) = entry.last_known_sink_name.replace(device.id.clone()) {
            if old != device.id {
                renamed.push((old, device.id.clone()));
            }
        }
        entry.last_seen = Some(now.into());
        entry.identifiers = device.identifiers.clone().map(|ids| IdentifiersConfig {
            serial: ids.serial,
            bus_path: ids.bus_path,
            vendor_id: ids.vendor_id,
            product_id: ids.product_id,
            alsa_long_card_name: ids.alsa_long_card_name,
            bluetooth_mac: ids.bluetooth_mac,
            bluetooth_codec: ids.bluetooth_codec,
        });
    }
    (renamed, blocked)
}

/// Applies the saved limit, or the default to sinks that a player or a zone uses.
/// A zone has its own volume and must not get quieter twice.
pub async fn set_start_volume(app: &App, device: &Device) {
    let limit = app.saved_devices.read(|saved| {
        saved
            .get(&device.key())
            .and_then(|settings| settings.max_volume)
    });
    let used = device.sink_type.is_none()
        && (app.sinks.plays_on(&device.id)
            || app
                .saved_players
                .read(|players| players.values().any(|player| player.device == device.id)));
    if let Some(percent) = limit.or(used.then_some(DEFAULT_HARDWARE_VOLUME)) {
        if let Err(error) = set_volume(app, &device.id, percent).await {
            tracing::warn!("{error}");
        }
    }
}

pub async fn set_volume(app: &App, sink: &str, percent: i32) -> Result<()> {
    let percent = percent.clamp(0, 100);
    if !app.env.mock {
        pactl::run(&["set-sink-volume", sink, &format!("{percent}%")])
            .await
            .map_err(Error::internal)?;
    }
    tracing::info!("Hardware volume of {sink} set to {percent}%");
    Ok(())
}

/// Changes the saved settings of a device and shows them in the list.
pub fn change_settings(
    app: &App,
    id: &str,
    change: impl FnOnce(&mut DeviceConfig),
) -> Result<Device> {
    let device = app.devices.get(id)?;
    let settings = app.saved_devices.update(|saved| {
        let entry = saved.entry(device.key()).or_default();
        entry.last_known_sink_name = Some(id.into());
        change(entry);
        entry.clone()
    })?;
    app.devices.list.send_modify(|list| {
        if let Some(device) = list.iter_mut().find(|device| device.id == id) {
            device.alias = settings.alias.or(app.sinks.description(id));
            device.hidden = settings.hidden;
        }
    });
    Ok(device)
}

/// Follows PulseAudio for as long as the program runs.
pub async fn watch(app: Arc<App>) {
    if app.env.mock {
        return;
    }
    let changed = Notify::new();
    loop {
        let refreshing = async {
            loop {
                changed.notified().await;
                // One card brings several events.
                tokio::time::sleep(Duration::from_millis(200)).await;
                if let Err(error) = refresh(&app).await {
                    tracing::warn!("{error}");
                }
            }
        };
        let reason = tokio::select! {
            ended = pactl::watch_sinks(&changed) => ended.unwrap_err(),
            () = refreshing => unreachable!("the loop above never ends"),
        };
        // Without PulseAudio there are no outputs. Players wait until it is back.
        app.cards.forget().await;
        if !app.devices.list.send_replace(Vec::new()).is_empty() {
            tracing::warn!("{reason}");
            app.status.send("DeviceListChanged", &[]);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Asks ALSA what the card can do. PulseAudio only knows the current format.
fn capabilities(device: &Device) -> (Capabilities, &'static str) {
    let from_alsa = device.card_index.and_then(|card| {
        ["/host/asound", "/proc/asound"].iter().find_map(|root| {
            let read = |file| std::fs::read_to_string(format!("{root}/card{card}/{file}")).ok();
            read("codec#0")
                .and_then(|text| parse_hda(&text))
                .or_else(|| read("stream0").and_then(|text| parse_usb(&text)))
        })
    });
    let (source, (rates, depths)) = match from_alsa {
        Some(found) => ("Alsa", found),
        None => (
            "PulseAudioMax",
            (
                vec![device.default_sample_rate],
                vec![device.bit_depth.unwrap_or(32)],
            ),
        ),
    };
    let capabilities = Capabilities {
        max_channels: device.max_channels,
        preferred_sample_rate: rates.last().copied().unwrap_or(48_000),
        preferred_bit_depth: depths.last().copied().unwrap_or(16),
        supported_sample_rates: rates,
        supported_bit_depths: depths,
    };
    (capabilities, source)
}

type RatesAndDepths = (Vec<u32>, Vec<u8>);

fn parse_hda(text: &str) -> Option<RatesAndDepths> {
    let numbers = |name| numbers(text, &format!(r"{name}\s+\[0x[0-9a-fA-F]+\]:([ \d]+)"));
    known(
        numbers("rates"),
        numbers("bits").into_iter().map(|bits| bits as u8).collect(),
    )
}

fn parse_usb(text: &str) -> Option<RatesAndDepths> {
    let depths = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Format: "))
        .filter_map(|format| match format {
            f if f.contains("16") => Some(16),
            f if f.contains("24") => Some(24),
            f if f.contains("32") || f.starts_with("FLOAT") => Some(32),
            _ => None,
        })
        .collect();
    known(numbers(text, r"Rates:([ ,\d]+)"), depths)
}

fn numbers(text: &str, pattern: &str) -> Vec<u32> {
    Regex::new(pattern)
        .expect("valid pattern")
        .captures_iter(text)
        .flat_map(|found| {
            let list = found[1].to_string();
            list.split([' ', ','])
                .filter_map(|n| n.parse().ok())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn known(mut rates: Vec<u32>, mut depths: Vec<u8>) -> Option<RatesAndDepths> {
    if rates.is_empty() || depths.is_empty() {
        return None;
    }
    rates.sort_unstable();
    rates.dedup();
    depths.sort_unstable();
    depths.dedup();
    Some((rates, depths))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, path: &str, serial: &str) -> Device {
        Device {
            id: id.into(),
            identifiers: Some(Identifiers {
                bus_path: Some(path.into()),
                serial: Some(serial.into()).filter(|serial: &String| !serial.is_empty()),
                ..Identifiers::default()
            }),
            ..Device::default()
        }
    }

    #[test]
    fn keys_match_the_csharp_version() {
        let mut card = device("a", "/devices/pci0000:00/0000:00:1f.3/sound/card0", "");
        assert_eq!(
            card.key(),
            "path__devices_pci0000_00_0000_00_1f_3_sound_card0"
        );
        card.identifiers = Some(Identifiers {
            serial: Some("00:1A:7D".into()),
            ..Identifiers::default()
        });
        assert_eq!(card.key(), "serial_00_1a_7d");
        card.identifiers = None;
        assert_eq!(card.key(), "sink_a");
    }

    #[test]
    fn settings_follow_the_device() {
        let mut saved = Saved::new();
        assert!(
            rematch(&mut saved, &[device("dac.analog", "usb1", "S1")], "1")
                .0
                .is_empty()
        );
        saved.get_mut("path_usb1").unwrap().alias = Some("Küche".into());

        // Another profile on the same port.
        let (renamed, _) = rematch(&mut saved, &[device("dac.surround", "usb1", "S1")], "2");
        assert_eq!(renamed, [("dac.analog".into(), "dac.surround".into())]);

        // Plugged into another port.
        let (renamed, _) = rematch(&mut saved, &[device("dac.2", "usb2", "S1")], "3");
        assert_eq!(renamed, [("dac.surround".into(), "dac.2".into())]);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved["path_usb2"].alias.as_deref(), Some("Küche"));
        assert_eq!(saved["path_usb2"].first_seen.as_deref(), Some("1"));
    }

    #[test]
    fn a_card_without_serial_keeps_its_port() {
        let mut saved = Saved::new();
        rematch(
            &mut saved,
            &[device("card_2", "usb3/3-1/sound/card2", "")],
            "1",
        );
        let (renamed, _) = rematch(
            &mut saved,
            &[
                device("card_1", "usb3/3-2/sound/card1", ""),
                device("card_3", "usb3/3-1/sound/card3", ""),
            ],
            "2",
        );
        assert_eq!(renamed, [("card_2".into(), "card_3".into())]);
        assert_eq!(saved.len(), 2);
    }

    #[test]
    fn twins_with_one_serial_are_never_confused() {
        let mut saved = Saved::new();
        rematch(
            &mut saved,
            &[device("a", "usb1", "0001"), device("b", "usb2", "0001")],
            "1",
        );
        assert!(rematch(&mut saved, &[device("c", "usb3", "0001")], "2")
            .0
            .is_empty());
        assert_eq!(
            saved["path_usb1"].last_known_sink_name.as_deref(),
            Some("a")
        );
    }

    #[test]
    fn alsa_number_swap_moves_both_assignments_together() {
        let before = [
            device("card_1", "usb1/sound/card1", ""),
            device("card_2", "usb2/sound/card2", ""),
        ];
        let after = [
            device("card_1", "usb2/sound/card1", ""),
            device("card_2", "usb1/sound/card2", ""),
        ];
        let mut saved = Saved::new();
        rematch(&mut saved, &before, "1");
        saved.get_mut(&before[0].key()).unwrap().alias = Some("Kitchen".into());
        assert!(!before[0].same_output(&after[0]));

        // The first card back gets a name assigned to a different room. Wait for the other card.
        let (renamed, blocked) = rematch(&mut saved, &after[..1], "2");
        assert!(renamed.is_empty());
        assert_eq!(blocked, HashSet::from(["card_1".into()]));

        let (renamed, blocked) = rematch(&mut saved, &after, "3");
        assert!(blocked.is_empty());
        assert_eq!(
            renamed,
            [
                ("card_2".into(), "card_1".into()),
                ("card_1".into(), "card_2".into())
            ]
        );
        assert_eq!(saved[&after[1].key()].alias.as_deref(), Some("Kitchen"));
        assert!(rematch(&mut saved, &after, "4").0.is_empty());
    }

    #[test]
    fn a_failed_save_keeps_reused_sink_names_reserved() {
        let (dir, app) = crate::line_in::tests::mock_app();
        let before = [
            device("card_1", "usb1/sound/card1", ""),
            device("card_2", "usb2/sound/card2", ""),
        ];
        assert!(remember(&app, &before).is_empty());
        let staging = dir.join("devices.yaml.tmp");
        std::fs::create_dir(&staging).unwrap();

        let after = [
            device("card_1", "usb2/sound/card1", ""),
            device("card_2", "usb1/sound/card2", ""),
        ];
        let staggered = remember(&app, &after[..1]);
        let both = remember(&app, &after);
        std::fs::remove_dir(&staging).unwrap();
        let recovered = remember(&app, &after);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(staggered, HashSet::from(["card_1".into()]));
        assert_eq!(both, HashSet::from(["card_1".into(), "card_2".into()]));
        assert!(recovered.is_empty());
    }

    #[test]
    fn a_bluetooth_codec_change_keeps_the_same_output() {
        let before = device("bluez_output", "bluetooth", "speaker");
        let mut after = before.clone();
        after.identifiers.as_mut().unwrap().bluetooth_codec = Some("aac".into());
        assert!(before.same_output(&after));
        assert_ne!(
            before, after,
            "the new codec is still visible to subscribers"
        );
        after.identifiers.as_mut().unwrap().serial = Some("other speaker".into());
        assert!(!before.same_output(&after));
    }

    #[tokio::test]
    async fn a_bluetooth_codec_change_notifies_the_web_interface() {
        let (dir, app) = crate::line_in::tests::mock_app();
        let original = refresh(&app).await.unwrap();
        let mut notifications = app.status.subscribe();
        let player_updates = {
            let app = app.clone();
            tokio::spawn(async move { app.players.broadcast(&app).await })
        };
        let first = tokio::time::timeout(Duration::from_secs(2), notifications.recv());
        assert!(first.await.unwrap().unwrap().contains("PlayerStatusUpdate"));
        app.devices.list.send_modify(|devices| {
            let ids = devices
                .iter_mut()
                .filter_map(|device| device.identifiers.as_mut())
                .find(|ids| ids.bluetooth_codec.as_deref() == Some("sbc"))
                .unwrap();
            ids.bluetooth_codec = Some("aac".into());
        });
        let refreshed = refresh(&app).await.unwrap();
        assert_eq!(refreshed, original);
        let notice = notifications.try_recv().unwrap();
        assert_eq!(
            &*notice,
            crate::signalr::invocation("DeviceListChanged", &[])
        );
        let update = tokio::time::timeout(Duration::from_secs(2), notifications.recv());
        assert!(update
            .await
            .unwrap()
            .unwrap()
            .contains("PlayerStatusUpdate"));
        player_updates.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sinks_of_one_card_get_their_own_keys() {
        let mut found = [device("hdmi0", "pci1", ""), device("hdmi1", "pci1", "")];
        make_keys_unique(&mut found);
        assert_eq!(found[0].key(), "path_pci1");
        assert_eq!(found[1].key(), "path_sink_hdmi1");
    }

    #[test]
    fn reads_what_cards_can_do() {
        let hda = "    rates [0x5e0]: 44100 48000 96000\n    bits [0xe]: 16 20 24\n    formats [0x1]: PCM\n";
        assert_eq!(
            parse_hda(hda),
            Some((vec![44_100, 48_000, 96_000], vec![16, 20, 24]))
        );
        let usb = "Playback:\n  Interface 1\n    Format: S32_LE\n    Rates: 44100, 48000, 384000\n    Bits: 24\n    Format: S16_LE\n    Rates: 44100\n";
        assert_eq!(
            parse_usb(usb),
            Some((vec![44_100, 48_000, 384_000], vec![16, 32]))
        );
        assert_eq!(parse_usb("Rates: 5000 - 48000 (continuous)"), None);
    }
}
