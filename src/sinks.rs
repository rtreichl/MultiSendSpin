//! Outputs made by the user: zones that use some channels of a card (remap), and
//! outputs that play on several others (combine).
//!
//! `load` compares what is wanted with what PulseAudio has. It runs with every refresh
//! of the outputs, so zones return with their sound card.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::app::App;
use crate::audio::pactl::{self, Module};
use crate::config::{self, SinkConfig, SinkType, YamlFile};
use crate::devices::{self, Device};
use crate::error::{Error, Result};

type Saved = BTreeMap<String, SinkConfig>;

pub struct Sinks {
    saved: YamlFile<Saved>,
    states: Mutex<BTreeMap<String, State>>,
    /// Deleted or to be loaded again.
    unload: Mutex<BTreeSet<String>>,
}

#[derive(Clone, Default)]
struct State {
    module: Option<u32>,
    error: Option<String>,
    /// What PulseAudio refused, to not ask for the same again and again.
    refused: Option<String>,
    created: String,
}

impl Sinks {
    pub fn new(dir: &Path) -> Self {
        let saved = YamlFile::<Saved>::load(dir, "custom-sinks.yaml");
        if saved.read(|sinks| config::normalize_sinks(&mut sinks.clone())) {
            if let Err(error) = saved.update(config::normalize_sinks) {
                tracing::error!("{error}");
            }
        }
        Self {
            saved,
            states: Default::default(),
            unload: Default::default(),
        }
    }

    pub fn description(&self, name: &str) -> Option<String> {
        self.saved
            .read(|sinks| sinks.get(name)?.description.clone())
    }

    pub fn kind(&self, name: &str) -> Option<SinkType> {
        self.saved.read(|sinks| Some(sinks.get(name)?.kind))
    }

    /// Whether a zone plays on this output.
    pub fn plays_on(&self, output: &str) -> bool {
        self.saved
            .read(|sinks| sinks.values().any(|sink| sink.inputs().contains(&output)))
    }

    /// Follows sound cards that got a new name.
    pub fn rename(&self, renamed: &[(String, String)]) {
        let new_name = |name: &str| renamed.iter().find(|(old, _)| old == name);
        let affected = self.saved.read(|sinks| {
            let mut inputs = sinks.values().flat_map(SinkConfig::inputs);
            inputs.any(|input| new_name(input).is_some())
        });
        if !affected {
            return;
        }
        let result = self.saved.update(|sinks| {
            for sink in sinks.values_mut() {
                for name in sink
                    .slaves
                    .iter_mut()
                    .flatten()
                    .chain(&mut sink.master_sink)
                {
                    if let Some((_, new)) = new_name(name) {
                        name.clone_from(new);
                        sink.slave_identifiers = None;
                        sink.master_sink_identifiers = None;
                    }
                }
            }
        });
        if let Err(error) = result {
            tracing::error!("{error}");
        }
    }

    fn set_state(&self, name: &str, change: impl FnOnce(&mut State)) {
        let mut states = self.states.lock();
        change(states.entry(name.into()).or_insert_with(|| State {
            created: jiff::Timestamp::now().to_string(),
            ..State::default()
        }));
    }
}

/// The arguments for `pactl load-module`, exactly as PulseAudio lists them afterwards.
fn module(sink: &SinkConfig) -> (&'static str, String) {
    let name = &sink.name;
    let (module, mut args) = match sink.kind {
        SinkType::Combine => (
            "module-combine-sink",
            format!("sink_name={name} slaves={}", sink.inputs().join(",")),
        ),
        SinkType::Remap => {
            let maps = sink.channel_mappings.as_deref().unwrap_or_default();
            let outputs: Vec<_> = maps.iter().map(|m| m.output_channel.as_str()).collect();
            let masters: Vec<_> = maps.iter().map(|m| m.master_channel.as_str()).collect();
            (
                "module-remap-sink",
                format!(
                    "sink_name={name} master={} channels={} channel_map={} master_channel_map={} remix={}",
                    sink.inputs().join(","),
                    sink.channels,
                    outputs.join(","),
                    masters.join(","),
                    sink.remix
                ),
            )
        }
    };
    let description: String = sink
        .description
        .iter()
        .flat_map(|text| text.chars())
        .filter(|c| !matches!(c, '\\' | '"' | '\'' | '\r' | '\0'))
        .map(|c| if c == '\n' { ' ' } else { c })
        .collect();
    if !description.trim().is_empty() {
        args += &format!(
            " sink_properties=\"device.description='{}'\"",
            description.trim()
        );
    }
    (module, args)
}

fn belongs_to(module: &Module, name: &str) -> bool {
    matches!(
        module.name.as_str(),
        "module-remap-sink" | "module-combine-sink"
    ) && module
        .args
        .split_whitespace()
        .filter_map(|arg| arg.strip_prefix("sink_name="))
        .any(|found| found.trim_matches(['"', '\'']) == name)
}

/// Zones can use other zones, which have to be loaded first. The flag marks circles.
fn in_order(sinks: &Saved) -> Vec<(&SinkConfig, bool)> {
    let mut order: Vec<(&SinkConfig, bool)> = Vec::new();
    let mut open: Vec<&SinkConfig> = sinks.values().collect();
    while !open.is_empty() {
        let (blocked, ready): (Vec<_>, Vec<_>) = open.iter().partition(|sink| {
            let mut inputs = sink.inputs().into_iter();
            inputs.any(|input| open.iter().any(|other| other.name == input))
        });
        if ready.is_empty() {
            order.extend(blocked.into_iter().map(|sink| (sink, true)));
            break;
        }
        order.extend(ready.into_iter().map(|sink| (sink, false)));
        open = blocked;
    }
    order
}

/// Why a zone cannot be loaded now.
fn obstacle(sink: &SinkConfig, circular: bool, found: &[Device]) -> Option<String> {
    if circular {
        return Some("The zone uses itself, directly or through another one".into());
    }
    if found.iter().any(|device| device.id == sink.name) {
        return Some(format!("There is already an output named '{}'", sink.name));
    }
    let output = |name: &str| found.iter().find(|device| device.id == name);
    if let Some(missing) = sink
        .inputs()
        .into_iter()
        .find(|name| output(name).is_none())
    {
        return Some(format!("Waiting for output '{missing}'"));
    }
    // PulseAudio would accept a missing channel and stay silent.
    let master = output(sink.master_sink.as_deref()?)?;
    let channels = master.channel_map.as_ref()?;
    let mut maps = sink.channel_mappings.iter().flatten();
    let missing = maps.find(|map| !channels.contains(&map.master_channel))?;
    Some(format!(
        "Output '{}' has no channel '{}' with its current card profile",
        master.id, missing.master_channel
    ))
}

/// A combined output without the cards that wait for their name, None if nothing is left of it.
fn remaining(sink: &SinkConfig, waiting: &HashSet<String>, found: &[Device]) -> Option<SinkConfig> {
    let mut sink = sink.clone();
    if sink.kind == SinkType::Combine && sink.inputs().iter().any(|id| waiting.contains(*id)) {
        let slaves = sink.slaves.get_or_insert_default();
        slaves.retain(|id| found.iter().any(|device| device.id == *id));
        if slaves.is_empty() {
            return None;
        }
    }
    Some(sink)
}

/// Loads what is missing and updates `found`. The caller makes sure that it runs only once at a time.
pub async fn load(
    app: &App,
    found: &mut Vec<Device>,
    waiting: HashSet<String>,
) -> std::result::Result<(), String> {
    let sinks = &app.sinks;
    let wanted = sinks.saved.read(Clone::clone);
    let order = in_order(&wanted);
    let mut blocked = waiting.clone();
    for (sink, _) in &order {
        // A combined output plays on with the others.
        if sink.kind == SinkType::Remap && sink.inputs().iter().any(|id| blocked.contains(*id)) {
            blocked.insert(sink.name.clone());
        }
    }
    let available = |device: &Device| !blocked.contains(&device.id);
    found.retain(available);
    let unload = sinks.unload.lock().clone();
    sinks
        .states
        .lock()
        .retain(|name, _| wanted.contains_key(name));
    if wanted.is_empty() && unload.is_empty() {
        return Ok(());
    }
    if app.env.mock {
        sinks.unload.lock().clear();
        simulate(sinks, &wanted, found);
        return Ok(());
    }
    let mut modules = pactl::modules().await?;
    for name in &unload {
        unload_all(&modules, name).await;
        sinks.unload.lock().remove(name);
        sinks.set_state(name, |state| state.refused = None);
    }
    sinks
        .states
        .lock()
        .retain(|name, _| wanted.contains_key(name));
    if !unload.is_empty() {
        modules = pactl::modules().await?;
        *found = pactl::sinks().await?;
        found.retain(available);
    }
    for (sink, circular) in order {
        let name = &sink.name;
        let loaded: Vec<_> = modules.iter().filter(|m| belongs_to(m, name)).collect();
        // Only one that plays already has to let go of the wrong card.
        let rest = if loaded.is_empty() {
            Some(sink.clone())
        } else {
            remaining(sink, &waiting, found)
        };
        let Some(sink) = rest.as_ref().filter(|_| !blocked.contains(name)) else {
            if !loaded.is_empty() {
                unload_all(&modules, name).await;
                // Zones that used it are gone now.
                modules = pactl::modules().await?;
                *found = pactl::sinks().await?;
                found.retain(available);
            }
            sinks.set_state(name, |state| {
                state.module = None;
                state.error = Some("Waiting for the sound cards to return".into());
            });
            continue;
        };
        let (kind, args) = module(sink);
        let obstacle = {
            // A sink that is about to be replaced is not in the way.
            let others: Vec<_> = found
                .iter()
                .filter(|device| loaded.is_empty() || device.id != *name)
                .cloned()
                .collect();
            obstacle(sink, circular, &others)
        };
        if let [module] = loaded[..] {
            // A combined output plays on without the missing ones, and PulseAudio adds them again.
            if (module.name == kind && module.args == args) || obstacle.is_some() {
                sinks.set_state(name, |state| {
                    state.module = Some(module.index);
                    state.error = None;
                });
                continue;
            }
        }
        if let Some(obstacle) = obstacle {
            sinks.set_state(name, |state| {
                if state.error.as_ref() != Some(&obstacle) {
                    tracing::warn!("Custom sink '{name}': {obstacle}");
                }
                state.module = None;
                state.error = Some(obstacle);
            });
            continue;
        }
        let inputs: Vec<_> = found
            .iter()
            .filter(|device| sink.inputs().contains(&device.id.as_str()))
            .map(|device| device.index)
            .collect();
        let attempt = format!("{args} {inputs:?}");
        let state = sinks.states.lock().get(name).cloned().unwrap_or_default();
        if state.refused.as_ref() == Some(&attempt) {
            continue;
        }
        if !loaded.is_empty() {
            unload_all(&modules, name).await;
        }
        let result = pactl::run(&["load-module", kind, &args]).await;
        match &result {
            Ok(_) => tracing::info!("Custom sink '{name}' loaded"),
            Err(error) => tracing::warn!("Custom sink '{name}': {error}"),
        }
        sinks.set_state(name, |state| {
            state.module = result.as_ref().ok().and_then(|id| id.trim().parse().ok());
            state.refused = result.is_err().then_some(attempt);
            state.error = result.err();
        });
        if let Some(volume) = sink.volume {
            if sinks.states.lock()[name].module.is_some() {
                if let Err(error) = devices::set_volume(app, name, volume).await {
                    tracing::warn!("{error}");
                }
            }
        }
        // Zones that used the old one are gone now.
        modules = pactl::modules().await?;
        *found = pactl::sinks().await?;
        found.retain(available);
    }
    Ok(())
}

async fn unload_all(modules: &[Module], name: &str) {
    for module in modules.iter().filter(|module| belongs_to(module, name)) {
        // It may be gone already, together with the output it used.
        if let Err(error) = pactl::run(&["unload-module", &module.index.to_string()]).await {
            tracing::debug!("{error}");
        }
    }
}

fn simulate(sinks: &Sinks, wanted: &Saved, found: &mut Vec<Device>) {
    for (sink, circular) in in_order(wanted) {
        let obstacle = obstacle(sink, circular, found);
        let index = 100 + found.len() as u32;
        if obstacle.is_none() {
            let maps = sink.channel_mappings.iter().flatten();
            let master = found.iter().find(|device| device.id == sink.inputs()[0]);
            let map = match sink.kind {
                SinkType::Remap => Some(maps.map(|map| map.output_channel.clone()).collect()),
                SinkType::Combine => master.and_then(|device| device.channel_map.clone()),
            };
            found.push(Device {
                index,
                id: sink.name.clone(),
                name: sink.description.clone().unwrap_or(sink.name.clone()),
                max_channels: map.as_ref().map_or(2, Vec::len) as u8,
                channel_map: map,
                ..Device::default()
            });
        }
        sinks.set_state(&sink.name, |state| {
            state.module = obstacle.is_none().then_some(index);
            state.error = obstacle;
        });
    }
}

/// On HAOS, PulseAudio would keep the zones when the add-on is gone.
pub async fn unload_wanted(app: &App) {
    let wanted = app.sinks.saved.read(Clone::clone);
    if let (false, Ok(modules)) = (wanted.is_empty(), pactl::modules().await) {
        for (sink, _) in in_order(&wanted).into_iter().rev() {
            unload_all(&modules, &sink.name).await;
        }
    }
}

pub fn views(app: &App) -> Vec<Value> {
    let sinks = app.sinks.saved.read(Clone::clone);
    sinks.values().map(|sink| view(app, sink)).collect()
}

fn view(app: &App, sink: &SinkConfig) -> Value {
    let state = app.sinks.states.lock().get(&sink.name).cloned();
    let state = state.unwrap_or_default();
    let remap = sink.kind == SinkType::Remap;
    let maps = sink.channel_mappings.as_ref().map(|maps| {
        let maps = maps.iter();
        maps.map(
            |m| json!({ "outputChannel": m.output_channel, "masterChannel": m.master_channel }),
        )
        .collect::<Vec<_>>()
    });
    json!({
        "name": sink.name,
        "type": sink.kind,
        "state": match (&state.module, &state.error) {
            (Some(_), _) => "Loaded",
            (_, Some(_)) => "Error",
            _ => "Created",
        },
        "description": sink.description,
        "moduleIndex": state.module,
        "pulseAudioSinkName": sink.name,
        "errorMessage": state.error,
        "createdAt": state.created,
        "slaves": sink.slaves,
        "masterSink": sink.master_sink,
        "channels": remap.then_some(sink.channels),
        "channelMappings": maps,
        "volume": sink.volume,
    })
}

pub fn get(app: &App, name: &str) -> Result<SinkConfig> {
    app.sinks
        .saved
        .read(|sinks| sinks.get(name).cloned())
        .ok_or_else(|| Error::not_found(format!("Zone '{name}' not found")))
}

pub fn one(app: &App, name: &str) -> Result<Value> {
    Ok(view(app, &get(app, name)?))
}

pub fn is_loaded(app: &App, name: &str) -> bool {
    let states = app.sinks.states.lock();
    states.get(name).is_some_and(|state| state.module.is_some())
}

pub fn require_loaded(app: &App, name: &str) -> Result<SinkConfig> {
    let sink = get(app, name)?;
    if is_loaded(app, name) {
        return Ok(sink);
    }
    Err(Error::bad_request(format!("Zone '{name}' is not loaded.")))
}

fn check(sink: &SinkConfig) -> Result<()> {
    let is_name = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
    };
    let fail = |message: &str| Err(Error::bad_request(message));
    if !is_name(&sink.name) || sink.name.len() > 100 {
        return fail("The name needs 1 to 100 letters, digits, dots, hyphens or underscores.");
    }
    if sink
        .description
        .iter()
        .any(|text| text.chars().count() > 200)
    {
        return fail("The description can have up to 200 characters.");
    }
    let inputs = sink.inputs();
    // These become arguments of a PulseAudio module.
    if !inputs.iter().all(|input| {
        !input.is_empty() && !input.contains(|c: char| c.is_whitespace() || "\"'\\,=".contains(c))
    }) {
        return fail("An output name is invalid.");
    }
    if sink.kind == SinkType::Combine {
        let different: BTreeSet<_> = inputs.iter().collect();
        if different.len() < 2 || different.len() != inputs.len() {
            return fail("At least two different outputs are required.");
        }
        return Ok(());
    }
    let maps = sink.channel_mappings.as_deref().unwrap_or_default();
    if inputs.is_empty() {
        return fail("A sound card is required.");
    }
    if !(1..=8).contains(&sink.channels) || maps.len() != usize::from(sink.channels) {
        return fail("One mapping for each of the 1 to 8 channels is required.");
    }
    if !maps
        .iter()
        .all(|map| is_name(&map.output_channel) && is_name(&map.master_channel))
    {
        return fail("A channel name is invalid.");
    }
    Ok(())
}

/// Saves a new sink only if it works.
/// Its sound cards get the same volume that they will have after the next start.
pub async fn create(app: &App, sink: SinkConfig) -> Result<Value> {
    check(&sink)?;
    let name = sink.name.clone();
    let inputs = sink.slaves.iter().flatten().chain(&sink.master_sink);
    let inputs: Vec<_> = inputs.cloned().collect();
    app.sinks.saved.update(|sinks| {
        if sinks.contains_key(&name) {
            return Err(Error::conflict(format!("Zone '{name}' already exists.")));
        }
        sinks.insert(name.clone(), sink);
        Ok(())
    })??;
    let failure = match devices::refresh(app).await {
        Err(error) => Some(error),
        Ok(_) if is_loaded(app, &name) => None,
        Ok(_) => {
            let states = app.sinks.states.lock();
            let reason = states.get(&name).and_then(|state| state.error.clone());
            Some(Error::bad_request(reason.unwrap_or_else(|| {
                "PulseAudio did not load the zone.".into()
            })))
        }
    };
    match failure {
        None => {
            for device in inputs.iter().filter_map(|input| app.devices.find(input)) {
                devices::set_start_volume(app, &device).await;
            }
            one(app, &name)
        }
        Some(error) => {
            delete(app, &name).await?;
            Err(error)
        }
    }
}

/// Assigned players and relays are kept, because the web UI deletes a sink to change it.
pub async fn delete(app: &App, name: &str) -> Result<()> {
    get(app, name)?;
    app.sinks.saved.update(|sinks| sinks.remove(name))?;
    unload_and_refresh(app, name).await;
    Ok(())
}

pub async fn reload(app: &App, name: &str) -> Result<Value> {
    get(app, name)?;
    unload_and_refresh(app, name).await;
    one(app, name)
}

async fn unload_and_refresh(app: &App, name: &str) {
    app.sinks.unload.lock().insert(name.into());
    // Without PulseAudio the sink is gone anyway, and the next refresh tries again.
    if let Err(error) = devices::refresh(app).await {
        tracing::warn!("{error}");
    }
}

pub async fn set_volume(app: &App, name: &str, volume: i32) -> Result<()> {
    require_loaded(app, name)?;
    devices::set_volume(app, name, volume).await?;
    app.sinks.saved.update(|sinks| {
        if let Some(sink) = sinks.get_mut(name) {
            sink.volume = Some(volume);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ChannelMapping;

    fn zone(name: &str, master: &str, maps: &[(&str, &str)]) -> SinkConfig {
        SinkConfig {
            name: name.into(),
            master_sink: Some(master.into()),
            channels: maps.len() as u8,
            channel_mappings: Some(
                maps.iter()
                    .map(|(output, master)| ChannelMapping {
                        output_channel: (*output).into(),
                        master_channel: (*master).into(),
                    })
                    .collect(),
            ),
            ..SinkConfig::default()
        }
    }

    fn both(name: &str, slaves: &[&str]) -> SinkConfig {
        SinkConfig {
            name: name.into(),
            kind: SinkType::Combine,
            slaves: Some(slaves.iter().map(|slave| (*slave).into()).collect()),
            ..SinkConfig::default()
        }
    }

    const REAR: [(&str, &str); 2] = [("front-left", "rear-left"), ("front-right", "rear-right")];

    #[test]
    fn module_arguments() {
        let mut sink = zone("z", "card", &REAR);
        sink.description = Some("Küche \"Süd\"\n1 ".into());
        let (kind, args) = module(&sink);
        assert_eq!(kind, "module-remap-sink");
        assert_eq!(args, "sink_name=z master=card channels=2 channel_map=front-left,front-right master_channel_map=rear-left,rear-right remix=false sink_properties=\"device.description='Küche Süd 1'\"");
        let (kind, args) = module(&both("all", &["a", "b"]));
        assert_eq!(
            (kind, args.as_str()),
            ("module-combine-sink", "sink_name=all slaves=a,b")
        );
        let loaded = Module {
            index: 1,
            name: kind.into(),
            args,
        };
        assert!(belongs_to(&loaded, "all") && !belongs_to(&loaded, "al"));
    }

    #[test]
    fn inputs_come_first() {
        let sinks = [
            both("a", &["b", "c"]),
            zone("b", "c", &REAR),
            zone("c", "card", &REAR),
            zone("x", "y", &REAR),
            zone("y", "x", &REAR),
        ];
        let sinks = sinks.map(|sink| (sink.name.clone(), sink)).into();
        let order: Vec<_> = in_order(&sinks)
            .into_iter()
            .map(|(sink, circular)| (sink.name.as_str(), circular))
            .collect();
        assert_eq!(
            order,
            [
                ("c", false),
                ("b", false),
                ("a", false),
                ("x", true),
                ("y", true)
            ]
        );
    }

    #[test]
    fn says_what_is_missing() {
        let card = |channels: &[&str]| Device {
            id: "card".into(),
            channel_map: Some(channels.iter().map(|c| (*c).into()).collect()),
            ..Device::default()
        };
        let sink = zone("z", "card", &REAR);
        assert!(obstacle(&sink, false, &[]).unwrap().contains("Waiting"));
        let stereo = [card(&["front-left", "front-right"])];
        assert!(obstacle(&sink, false, &stereo)
            .unwrap()
            .contains("rear-left"));
        let quad = [card(&[
            "front-left",
            "front-right",
            "rear-left",
            "rear-right",
        ])];
        assert_eq!(obstacle(&sink, false, &quad), None);
        assert!(obstacle(&zone("card", "card", &REAR), false, &quad).is_some());
    }

    #[test]
    fn a_combined_output_leaves_out_a_card_that_waits_for_its_name() {
        let found = ["b", "c"].map(|id| Device {
            id: id.into(),
            ..Device::default()
        });
        let left = |slaves: &[&str], waiting: &[&str]| {
            let waiting = waiting.iter().map(|id| id.to_string()).collect();
            remaining(&both("all", slaves), &waiting, &found).map(|sink| sink.inputs().join(","))
        };
        assert_eq!(left(&["a", "b", "x", "c"], &["a"]).unwrap(), "b,c");
        assert_eq!(left(&["a", "x"], &["a"]), None);
        // PulseAudio itself brings back everything else that is missing.
        assert_eq!(left(&["b", "x"], &["a"]).unwrap(), "b,x");
        let zone = zone("z", "a", &REAR);
        assert_eq!(
            remaining(&zone, &["a".into()].into(), &found)
                .unwrap()
                .inputs(),
            ["a"]
        );
    }

    #[test]
    fn rejects_what_could_change_the_module() {
        assert!(check(&zone("z", "card", &REAR)).is_ok());
        assert!(check(&zone("z z", "card", &REAR)).is_err());
        assert!(check(&zone("z", "card remix=true", &REAR)).is_err());
        assert!(check(&zone("z", "card", &[("mono", "a b")])).is_err());
        assert!(check(&zone("z", "card", &[])).is_err());
        assert!(check(&both("z", &["a", "a"])).is_err());
    }

    #[test]
    fn old_mono_zones_stop_playing_everywhere() {
        let yaml = "bad:\n  name: bad\n  type: Remap\n  master_sink: card\n  channels: 1\n  channel_mappings:\n  - output_channel: mono\n    master_channel: rear-left\n  remix: true\n";
        let mut sinks: Saved = serde_yaml_ng::from_str(yaml).unwrap();
        assert!(config::normalize_sinks(&mut sinks));
        assert!(!sinks["bad"].remix);
        let sink = sinks.get_mut("bad").unwrap();
        (sink.remix, sink.remix_explicit) = (true, Some(true));
        assert!(!config::normalize_sinks(&mut sinks));
    }
}
