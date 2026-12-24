//! Sound cards: which outputs they offer (their profile), and whether they are muted.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::app::App;
use crate::audio::pactl;
use crate::config::{CardConfig, YamlFile};
use crate::devices::{self, sanitize, Device, Identifiers};
use crate::error::{Error, Result};

type Saved = BTreeMap<String, CardConfig>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    pub index: u32,
    /// A new one after every plugging.
    #[serde(skip)]
    pub pulse_index: u32,
    pub name: String,
    pub driver: String,
    pub description: Option<String>,
    pub profiles: Vec<Profile>,
    pub active_profile: String,
    pub identifiers: Option<Identifiers>,
    /// Outputs of the card have the same one.
    #[serde(skip)]
    pub owner_module: Option<u32>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub name: String,
    pub description: String,
    pub sinks: u32,
    pub sources: u32,
    pub priority: u32,
    pub is_available: bool,
}

impl Card {
    /// The key in card-profiles.yaml.
    fn key(&self) -> String {
        let ids = self.identifiers.as_ref();
        ids.and_then(Identifiers::key)
            .unwrap_or_else(|| format!("card_{}", sanitize(&self.name)))
    }

    fn title(&self) -> &str {
        self.description.as_ref().unwrap_or(&self.name)
    }
}

/// The key without the card number, which can change whenever the card is plugged in.
fn place(key: &str) -> Option<&str> {
    let (place, number) = key.rsplit_once("_sound_card")?;
    number.parse::<u32>().is_ok().then_some(place)
}

/// Under which key the settings of a card are saved.
fn saved_key(saved: &Saved, card: &Card) -> Option<String> {
    let key = card.key();
    if saved.contains_key(&key) {
        return Some(key);
    }
    let mut same = saved
        .keys()
        .filter(|old| place(old).is_some() && place(old) == place(&key));
    match (same.next(), same.next()) {
        (Some(old), None) => Some(old.clone()),
        // The first versions used the name.
        _ => saved.contains_key(&card.name).then(|| card.name.clone()),
    }
}

pub struct Cards {
    saved: YamlFile<Saved>,
    /// Cards that already got their saved profile.
    done: tokio::sync::Mutex<HashSet<u32>>,
    mock: Mutex<Mock>,
}

struct Mock {
    cards: Vec<Card>,
    muted: HashSet<String>,
    max_volume: BTreeMap<String, i32>,
}

impl Cards {
    pub fn new(dir: &Path) -> Self {
        Self {
            saved: YamlFile::load(dir, "card-profiles.yaml"),
            done: Default::default(),
            mock: Mutex::new(Mock {
                cards: serde_json::from_str(include_str!("mock_cards.json"))
                    .expect("valid mock cards"),
                muted: HashSet::new(),
                max_volume: BTreeMap::new(),
            }),
        }
    }

    /// After a restart, PulseAudio counts from zero again.
    pub async fn forget(&self) {
        self.done.lock().await.clear();
    }

    fn settings(&self, card: &Card) -> Option<CardConfig> {
        self.saved
            .read(|saved| saved.get(&saved_key(saved, card)?).cloned())
    }

    fn save(&self, card: &Card, change: impl FnOnce(&mut CardConfig)) -> Result<()> {
        self.saved.update(|saved| {
            let old = saved_key(saved, card).and_then(|key| saved.remove(&key));
            let mut settings = old.unwrap_or_else(|| CardConfig {
                profile_name: card.active_profile.clone(),
                ..CardConfig::default()
            });
            settings.card_name.clone_from(&card.name);
            change(&mut settings);
            saved.insert(card.key(), settings);
        })
    }
}

async fn list(app: &App) -> Result<Vec<Card>> {
    if app.env.mock {
        Ok(app.cards.mock.lock().cards.clone())
    } else {
        pactl::cards().await.map_err(Error::internal)
    }
}

async fn find(app: &App, name: &str) -> Result<Card> {
    let mut cards = list(app).await?;
    let position = cards
        .iter()
        .position(|card| card.name == name)
        .or_else(|| {
            let index: u32 = name.parse().ok()?;
            cards.iter().position(|card| card.index == index)
        })
        .ok_or_else(|| Error::not_found(format!("Card '{name}' not found.")))?;
    Ok(cards.swap_remove(position))
}

fn outputs<'a>(card: &Card, sinks: &'a [Device]) -> Vec<&'a Device> {
    sinks
        .iter()
        .filter(|sink| sink.owner_module.is_some() && sink.owner_module == card.owner_module)
        .collect()
}

/// Gives cards that are new since the last call their saved profile and mute state.
/// Returns the modules of all present cards.
pub async fn restore(app: &App) -> std::result::Result<HashSet<u32>, String> {
    let mut done = app.cards.done.lock().await;
    let cards = pactl::cards().await?;
    let modules = cards.iter().filter_map(|card| card.owner_module).collect();
    done.retain(|index| cards.iter().any(|card| card.pulse_index == *index));
    for card in cards {
        if !done.insert(card.pulse_index) {
            continue;
        }
        let Some(settings) = app.cards.settings(&card) else {
            continue;
        };
        let wanted = &settings.profile_name;
        if !wanted.is_empty() && *wanted != card.active_profile {
            match card.profiles.iter().find(|p| p.name == *wanted) {
                Some(profile) if profile.is_available => {
                    match change_profile(&card.name, wanted).await {
                        Ok(_) => {
                            tracing::info!("Sound card {} is back to {wanted}", card.title())
                        }
                        Err(error) => {
                            tracing::warn!("{error}");
                            done.remove(&card.pulse_index);
                        }
                    }
                }
                _ => tracing::warn!("Sound card {} has no profile {wanted} now", card.title()),
            }
        }
        if let Some(muted) = settings.boot_muted {
            if let Err(error) = mute_outputs(app, &card, muted).await {
                tracing::warn!("{error}");
            }
        }
    }
    Ok(modules)
}

/// A card that just got power may refuse at first, and no event tells when it is ready.
async fn change_profile(card: &str, profile: &str) -> std::result::Result<String, String> {
    let mut attempts = 0;
    loop {
        let result = pactl::run(&["set-card-profile", card, profile]).await;
        attempts += 1;
        if result.is_ok() || attempts == 5 {
            return result;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Returns how many outputs the card has.
async fn mute_outputs(app: &App, card: &Card, muted: bool) -> Result<usize> {
    if app.env.mock {
        let set = &mut app.cards.mock.lock().muted;
        if muted {
            set.insert(card.name.clone());
        } else {
            set.remove(&card.name);
        }
        return Ok(1);
    }
    let sinks = pactl::sinks().await.map_err(Error::internal)?;
    let outputs = outputs(card, &sinks);
    for sink in &outputs {
        pactl::run(&["set-sink-mute", &sink.id, if muted { "1" } else { "0" }])
            .await
            .map_err(Error::internal)?;
    }
    Ok(outputs.len())
}

pub async fn views(app: &App) -> Result<Vec<Value>> {
    let cards = list(app).await?;
    let sinks = if app.env.mock {
        Vec::new()
    } else {
        pactl::sinks().await.map_err(Error::internal)?
    };
    Ok(cards.iter().map(|card| view(app, card, &sinks)).collect())
}

pub async fn one(app: &App, name: &str) -> Result<Value> {
    let name = find(app, name).await?.name;
    let mut views = views(app).await?;
    views.retain(|view| view["name"] == name);
    let gone = || Error::not_found(format!("Card '{name}' not found."));
    views.pop().ok_or_else(gone)
}

pub fn saved(app: &App) -> Value {
    let saved = app.cards.saved.read(Clone::clone);
    let profiles: serde_json::Map<_, _> = saved
        .into_iter()
        .map(|(key, card)| {
            let view = json!({
                "cardName": card.card_name,
                "profileName": card.profile_name,
                "bootMuted": card.boot_muted,
            });
            (key, view)
        })
        .collect();
    json!({ "count": profiles.len(), "profiles": profiles })
}

pub async fn remove_saved(app: &App, name: &str) -> Result<()> {
    let card = find(app, name).await?;
    app.cards
        .saved
        .update(|saved| saved_key(saved, &card).and_then(|key| saved.remove(&key)))?
        .map(|_| ())
        .ok_or_else(|| Error::not_found(format!("No saved profile found for card '{name}'.")))
}

fn view(app: &App, card: &Card, sinks: &[Device]) -> Value {
    let (muted, max_volume) = if app.env.mock {
        let mock = app.cards.mock.lock();
        let volume = mock.max_volume.get(&card.name).copied();
        (Some(mock.muted.contains(&card.name)), volume)
    } else {
        let outputs = outputs(card, sinks);
        let muted = (!outputs.is_empty()).then(|| outputs.iter().all(|sink| sink.muted));
        let volume = app.saved_devices.read(|saved| {
            let mut settings = outputs.iter().filter_map(|sink| saved.get(&sink.key()));
            settings.find_map(|settings| settings.max_volume)
        });
        (muted, volume)
    };
    let boot_muted = app.cards.settings(card).and_then(|s| s.boot_muted);
    let mut view = json!(card);
    view["isMuted"] = json!(muted);
    view["bootMuted"] = json!(boot_muted);
    view["bootMuteMatchesCurrent"] = json!(boot_muted.is_some() && boot_muted == muted);
    view["maxVolume"] = json!(max_volume);
    view
}

pub async fn set_profile(app: &App, name: &str, profile: &str) -> Result<Value> {
    let card = find(app, name).await?;
    let Some(wanted) = card.profiles.iter().find(|p| p.name == profile) else {
        let names: Vec<_> = card.profiles.iter().map(|p| p.name.as_str()).collect();
        return Err(Error::bad_request(format!(
            "Invalid profile '{profile}'. Available profiles: {}",
            names.join(", ")
        )));
    };
    if !wanted.is_available {
        return Err(Error::bad_request(format!(
            "Profile '{profile}' is not available."
        )));
    }
    if app.env.mock {
        for mock in &mut app.cards.mock.lock().cards {
            if mock.name == card.name {
                mock.active_profile = profile.into();
            }
        }
    } else {
        pactl::run(&["set-card-profile", &card.name, profile])
            .await
            .map_err(Error::internal)?;
    }
    app.cards
        .save(&card, |settings| settings.profile_name = profile.into())?;
    tracing::info!(
        "Sound card {} changed from {} to {profile}",
        card.title(),
        card.active_profile
    );
    let muted = app.cards.settings(&card).and_then(|s| s.boot_muted);
    mute_outputs(app, &card, muted.unwrap_or(false)).await?;
    devices::refresh(app).await?;
    Ok(json!({
        "success": true,
        "message": format!("Profile changed to '{profile}'."),
        "status": "Success",
        "cardName": card.name,
        "activeProfile": profile,
        "previousProfile": card.active_profile,
    }))
}

pub async fn set_mute(app: &App, name: &str, muted: bool) -> Result<Value> {
    let card = find(app, name).await?;
    if mute_outputs(app, &card, muted).await? == 0 {
        return Err(Error::internal(format!(
            "No sinks found for card '{}'.",
            card.name
        )));
    }
    Ok(json!({
        "success": true,
        "message": if muted { "Card muted." } else { "Card unmuted." },
        "status": "Success",
        "cardName": card.name,
        "isMuted": muted,
    }))
}

pub async fn set_boot_mute(app: &App, name: &str, muted: bool) -> Result<Value> {
    let card = find(app, name).await?;
    app.cards
        .save(&card, |settings| settings.boot_muted = Some(muted))?;
    let state = if muted { "muted" } else { "unmuted" };
    Ok(json!({
        "success": true,
        "message": format!("Card will boot {state}."),
        "cardName": card.name,
        "bootMuted": muted,
    }))
}

pub async fn set_max_volume(app: &App, name: &str, limit: Option<i32>) -> Result<Value> {
    let card = find(app, name).await?;
    if app.env.mock {
        let volumes = &mut app.cards.mock.lock().max_volume;
        match limit {
            Some(limit) => volumes.insert(card.name.clone(), limit),
            None => volumes.remove(&card.name),
        };
    } else {
        let sinks = pactl::sinks().await.map_err(Error::internal)?;
        let outputs = outputs(&card, &sinks);
        if outputs.is_empty() {
            return Err(Error::internal(format!(
                "No sinks found for card '{}'.",
                card.name
            )));
        }
        for sink in outputs {
            devices::change_settings(app, &sink.id, |settings| settings.max_volume = limit)?;
            if let Some(limit) = limit {
                devices::set_volume(app, &sink.id, limit).await?;
            }
        }
    }
    let message = match limit {
        Some(limit) => format!("Max volume set to {limit}%."),
        None => "Max volume limit cleared (using default 100%).".into(),
    };
    Ok(json!({
        "success": true,
        "message": message,
        "cardName": card.name,
        "maxVolume": limit,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_follow_a_card_with_a_new_number() {
        let card = |path: &str| Card {
            index: 0,
            pulse_index: 0,
            name: "alsa_card.alsa_card_2".into(),
            driver: String::new(),
            description: None,
            profiles: Vec::new(),
            active_profile: String::new(),
            identifiers: Some(Identifiers {
                bus_path: Some(path.into()),
                ..Identifiers::default()
            }),
            owner_module: None,
        };
        let mut saved = Saved::new();
        let old = card("/devices/usb3/3-1/3-1:1.0/sound/card2");
        assert_eq!(old.key(), "path__devices_usb3_3_1_3_1_1_0_sound_card2");
        saved.insert(old.key(), CardConfig::default());
        let moved = card("/devices/usb3/3-1/3-1:1.0/sound/card3");
        assert_eq!(saved_key(&saved, &moved), Some(old.key()));
        // Another port is another card.
        let other = card("/devices/usb3/3-2/3-2:1.0/sound/card2");
        assert_eq!(saved_key(&saved, &other), None);
    }
}
