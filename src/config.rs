//! The YAML files in the config folder. Names and keys match the C# version.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;

use crate::error::{Error, Result};

/// One YAML file, kept in memory and written back on every change.
pub struct YamlFile<T> {
    path: PathBuf,
    data: Mutex<T>,
    private: bool,
    /// Why the file could not be read. It is then never overwritten.
    broken: Option<String>,
}

impl<T: Clone + Default + DeserializeOwned + Serialize> YamlFile<T> {
    pub fn load(dir: &Path, name: &str) -> Self {
        Self::load_with(dir, name, false, |path| std::fs::read_to_string(path))
    }

    pub fn load_private(dir: &Path, name: &str) -> Self {
        Self::load_private_with(dir, name, |file| {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
        })
    }

    fn load_private_with(
        dir: &Path,
        name: &str,
        restrict: impl FnOnce(&std::fs::File) -> std::io::Result<()>,
    ) -> Self {
        Self::load_with(dir, name, true, |path| {
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
                .open(path)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() {
                return Err(std::io::ErrorKind::InvalidInput.into());
            }
            if metadata.permissions().mode() & 0o777 != 0o600 {
                if let Err(error) = restrict(&file) {
                    tracing::warn!(
                        "Could not restrict permissions on {}: {error}",
                        path.display()
                    );
                }
            }
            let mut text = String::new();
            file.read_to_string(&mut text)?;
            Ok(text)
        })
    }

    fn load_with(
        dir: &Path,
        name: &str,
        private: bool,
        read: impl FnOnce(&Path) -> std::io::Result<String>,
    ) -> Self {
        let path = dir.join(name);
        let (data, broken) = match read(&path) {
            Ok(text) if text.trim().is_empty() => (T::default(), None),
            Ok(text) => match serde_yaml_ng::from_str(&text) {
                Ok(data) => (data, None),
                Err(error) => (T::default(), Some(error.to_string())),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (T::default(), None),
            Err(error) => (T::default(), Some(error.to_string())),
        };
        if let Some(error) = &broken {
            tracing::error!(
                "{} is not readable, changes will not be saved: {error}",
                path.display()
            );
        }
        Self {
            path,
            data: Mutex::new(data),
            private,
            broken,
        }
    }

    pub fn read<R>(&self, read: impl FnOnce(&T) -> R) -> R {
        read(&self.data.lock())
    }

    /// Changes the data and saves it. Nothing changes when saving fails.
    pub fn update<R>(&self, change: impl FnOnce(&mut T) -> R) -> Result<R> {
        if let Some(error) = &self.broken {
            return Err(Error::internal(format!(
                "{} is not readable, repair or remove it and restart: {error}",
                self.path.display()
            )));
        }
        let mut data = self.data.lock();
        let mut next = data.clone();
        let result = change(&mut next);
        self.write(&next).map_err(|error| {
            Error::internal(format!("saving {} failed: {error}", self.path.display()))
        })?;
        *data = next;
        Ok(result)
    }

    fn write(&self, data: &T) -> std::io::Result<()> {
        let text = serde_yaml_ng::to_string(data).map_err(std::io::Error::other)?;
        let mode = if self.private {
            0o600
        } else {
            // Use the target's mode when loading through a symlink. The rename still
            // replaces the directory entry, so saving cannot overwrite another file.
            match std::fs::metadata(&self.path) {
                Ok(metadata) => metadata.permissions().mode() & 0o666,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0o666,
                Err(error) => return Err(error),
            }
        };
        let staged = self.path.with_extension("yaml.tmp");
        match std::fs::remove_file(&staged) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&staged)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(staged, &self.path)
    }
}

pub type Players = BTreeMap<String, PlayerConfig>;
pub type Devices = BTreeMap<String, DeviceConfig>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerConfig {
    /// Names the folder with the key that identifies the player to the server.
    pub identity_id: String,
    /// Lets the setup wizard retry when the response to a successful save is lost.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onboarding_request_id: Option<[u32; 4]>,
    pub name: String,
    pub device: String,
    pub provider: String,
    pub autostart: bool,
    pub auto_resume: bool,
    /// Written by old versions with the opposite sign, see `normalize`.
    pub delay_ms: i32,
    pub output_delay_ms: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    pub volume: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advertised_format: Option<String>,
    pub buffer_size_ms: i32,
    // Only kept so that the C# version can still read its own settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port_audio_device_index: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Value>,
}

impl Default for PlayerConfig {
    fn default() -> Self {
        Self {
            identity_id: String::new(),
            onboarding_request_id: None,
            name: String::new(),
            device: String::new(),
            provider: "sendspin".into(),
            autostart: true,
            auto_resume: false,
            delay_ms: 0,
            output_delay_ms: None,
            server: None,
            volume: Some(75),
            advertised_format: None,
            buffer_size_ms: 100,
            port_audio_device_index: None,
            extra: None,
        }
    }
}

impl PlayerConfig {
    pub fn delay(&self) -> u16 {
        self.output_delay_ms
            .unwrap_or(-self.delay_ms)
            .clamp(0, 5000) as u16
    }

    pub fn volume(&self) -> u8 {
        self.volume.unwrap_or(75).clamp(0, 100) as u8
    }
}

/// Fills in what older files lack. Returns whether anything changed.
pub fn normalize(players: &mut Players) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut changed = false;
    for (name, player) in players {
        if player.name != *name {
            player.name.clone_from(name);
            changed = true;
        }
        if player.output_delay_ms.is_none() {
            player.output_delay_ms = Some(player.delay().into());
            player.delay_ms = 0;
            changed = true;
        }
        changed |= require_id(&mut player.identity_id, &mut seen);
    }
    changed
}

/// Replaces an id that is used twice or invalid. It becomes a folder name, so nothing but a
/// real id may pass.
fn require_id(id: &mut String, seen: &mut std::collections::HashSet<String>) -> bool {
    let valid = id.len() == 36
        && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && id.chars().any(|c| c != '0' && c != '-');
    if valid && seen.insert(id.clone()) {
        return false;
    }
    *id = new_id();
    seen.insert(id.clone());
    true
}

/// An audio input that Music Assistant can listen to.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LineInConfig {
    pub identity_id: String,
    pub name: String,
    /// The PulseAudio source.
    pub device: String,
    /// The sound card. Missing in files of the C# version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifiers: Option<IdentifiersConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The key of the server that the user allowed this input in. No other one may listen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    /// Listens all the time and tells the server when something plays.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto_start: bool,
}

pub fn normalize_line_ins(entries: &mut [LineInConfig]) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut changed = false;
    for entry in entries {
        if require_id(&mut entry.identity_id, &mut seen) {
            changed = true;
            tracing::warn!(
                "Line-in '{}' had no usable id and got a new one. Approve it in Music Assistant again.",
                entry.name
            );
        }
    }
    changed
}

pub fn new_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/uuid")
        .expect("Linux provides random ids")
        .trim()
        .into()
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub last_known_sink_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifiers: Option<IdentifiersConfig>,
    pub first_seen: Option<String>,
    pub last_seen: Option<String>,
    pub hidden: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_volume: Option<i32>,
    // Volume buttons are not supported, but the setting survives.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hid_buttons: Option<Value>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IdentifiersConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bus_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alsa_long_card_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bluetooth_mac: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bluetooth_codec: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub buffer_seconds: u32,
}

impl Default for Settings {
    fn default() -> Self {
        let from_env = std::env::var("BUFFER_SECONDS").ok();
        Self {
            buffer_seconds: from_env
                .and_then(|value| value.parse().ok())
                .map_or(30, |seconds: u32| seconds.clamp(5, 30)),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Onboarding {
    pub completed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    pub devices_configured: u32,
    pub players_created: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CardConfig {
    pub card_name: String,
    pub profile_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boot_muted: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum SinkType {
    Combine,
    #[default]
    Remap,
}

/// The YAML file says `output_channel`, the API says `outputChannel`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChannelMapping {
    #[serde(alias = "outputChannel")]
    pub output_channel: String,
    #[serde(alias = "masterChannel")]
    pub master_channel: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SinkConfig {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: SinkType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slaves: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub master_sink: Option<String>,
    pub channels: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_mappings: Option<Vec<ChannelMapping>>,
    pub remix: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remix_explicit: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<i32>,
    // Only kept so that the C# version can still find the sound cards.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slave_identifiers: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub master_sink_identifiers: Option<Value>,
}

impl Default for SinkConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: SinkType::Remap,
            description: None,
            slaves: None,
            master_sink: None,
            channels: 2,
            channel_mappings: None,
            remix: false,
            remix_explicit: None,
            volume: None,
            slave_identifiers: None,
            master_sink_identifiers: None,
        }
    }
}

impl SinkConfig {
    /// The outputs that this one plays to.
    pub fn inputs(&self) -> Vec<&str> {
        let slaves = self.slaves.iter().flatten();
        let master = self.master_sink.iter();
        match self.kind {
            SinkType::Combine => slaves.map(String::as_str).collect(),
            SinkType::Remap => master.map(String::as_str).collect(),
        }
    }
}

/// Old versions let a mono sink play on all channels of its card by default. Returns whether anything changed.
pub fn normalize_sinks(sinks: &mut BTreeMap<String, SinkConfig>) -> bool {
    let mut changed = false;
    for (name, sink) in sinks {
        if sink.name != *name {
            sink.name.clone_from(name);
            changed = true;
        }
        let mono = sink.channels == 1
            && matches!(sink.channel_mappings.as_deref(), Some([map]) if map.output_channel == "mono");
        if sink.kind == SinkType::Remap && mono && sink.remix && sink.remix_explicit != Some(true) {
            sink.remix = false;
            changed = true;
        }
    }
    changed
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Triggers {
    pub enabled: bool,
    pub boards: Vec<BoardConfig>,
    // One board at the top level, written by old versions, see `normalize_triggers`.
    #[serde(skip_serializing)]
    ftdi_serial_number: Option<String>,
    #[serde(skip_serializing)]
    channel_count: Option<u8>,
    #[serde(skip_serializing)]
    triggers: Vec<TriggerConfig>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum BoardType {
    #[default]
    Unknown,
    Ftdi,
    UsbHid,
    Modbus,
    Lcus,
    Virtual,
    Mock,
    Gpio,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Behavior {
    #[default]
    AllOff,
    AllOn,
    NoChange,
}

/// Relays that are connected to the header of a Raspberry Pi. The file and the API spell it
/// differently.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GpioSettings {
    /// GPIO numbers in the order of the channels.
    pub lines: Vec<i64>,
    #[serde(alias = "activeLow")]
    pub active_low: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardConfig {
    pub board_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub board_type: BoardType,
    pub channel_count: u8,
    /// FTDI boards use the pins from the first one on. Without it, four relays use every second pin.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pins_in_order: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usb_path: Option<String>,
    pub startup_behavior: Behavior,
    pub shutdown_behavior: Behavior,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpio: Option<GpioSettings>,
    pub triggers: Vec<TriggerConfig>,
}

impl Default for BoardConfig {
    fn default() -> Self {
        Self {
            board_id: String::new(),
            display_name: None,
            board_type: BoardType::Unknown,
            channel_count: 8,
            pins_in_order: false,
            usb_path: None,
            startup_behavior: Behavior::AllOff,
            shutdown_behavior: Behavior::AllOff,
            gpio: None,
            triggers: Vec::new(),
        }
    }
}

impl BoardConfig {
    /// A board with its pins in order is driven like one with eight relays, some of them missing.
    pub fn driven_channels(&self) -> u8 {
        if self.pins_in_order {
            8
        } else {
            self.channel_count
        }
    }

    pub fn trigger(&self, channel: u8) -> TriggerConfig {
        let saved = self.triggers.iter().find(|t| t.channel == channel);
        saved.cloned().unwrap_or(TriggerConfig {
            channel,
            ..TriggerConfig::default()
        })
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TriggerConfig {
    pub channel: u8,
    pub custom_sink_names: Vec<String>,
    /// Written by old versions, see `normalize_triggers`.
    #[serde(skip_serializing)]
    pub custom_sink_name: Option<String>,
    pub off_delay_seconds: u32,
    pub on_delay_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone_name: Option<String>,
}

impl Default for TriggerConfig {
    fn default() -> Self {
        Self {
            channel: 0,
            custom_sink_names: Vec::new(),
            custom_sink_name: None,
            off_delay_seconds: 60,
            on_delay_seconds: 0.0,
            zone_name: None,
        }
    }
}

/// Moves what older files have in other places. Returns whether anything changed.
pub fn normalize_triggers(config: &mut Triggers) -> bool {
    let mut changed = false;
    let serial = config.ftdi_serial_number.take();
    let old = std::mem::take(&mut config.triggers);
    if config.boards.is_empty() && (serial.is_some() || !old.is_empty()) {
        config.boards.push(BoardConfig {
            board_id: serial.unwrap_or_default(),
            board_type: BoardType::Ftdi,
            channel_count: config.channel_count.unwrap_or(8),
            triggers: old,
            ..BoardConfig::default()
        });
        changed = true;
    }
    for board in &mut config.boards {
        board.channel_count = board.channel_count.clamp(1, 16);
        // Hand-written delays must not overflow a timer.
        for trigger in &mut board.triggers {
            trigger.off_delay_seconds = trigger.off_delay_seconds.min(3600);
            trigger.on_delay_seconds = trigger.on_delay_seconds.clamp(0.0, 3600.0);
            if let Some(name) = trigger.custom_sink_name.take() {
                if trigger.custom_sink_names.is_empty() && !name.is_empty() {
                    trigger.custom_sink_names.push(name);
                }
                changed = true;
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by the C# version, with numbers that are really text.
    const DEVICES: &str = "
path_card3:
  alias: Büro
  last_known_sink_name: alsa_output.usb-Focusrite
  identifiers:
    serial: 0001
    vendor_id: 1235
    product_id: 0101
  first_seen: 2026-12-24T14:42:04.2609230Z
  hidden: false
  max_volume: 80
  hid_buttons:
    enabled: true
";

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mss-{name}-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn existing_and_replaced_mqtt_files_are_private() {
        let dir = scratch("mqtt-mode");
        let path = dir.join("mqtt.yaml");
        let staged = path.with_extension("yaml.tmp");
        std::fs::write(&path, "password: sample\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mode = || std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let file = YamlFile::<BTreeMap<String, String>>::load_private(&dir, "mqtt.yaml");
        assert_eq!(mode(), 0o600);
        let other = dir.join("other");
        std::fs::write(&other, "unchanged").unwrap();
        std::os::unix::fs::symlink(&other, &staged).unwrap();
        file.update(|data| data.insert("password".into(), "replacement".into()))
            .unwrap();
        assert_eq!(mode(), 0o600);
        assert_eq!(std::fs::read_to_string(other).unwrap(), "unchanged");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn linked_private_settings_are_read_and_become_private() {
        let dir = scratch("linked-private");
        let path = dir.join("players.yaml");
        let target = dir.join("elsewhere.yaml");
        std::fs::write(&target, "name: Kitchen\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let file = YamlFile::<BTreeMap<String, String>>::load_private(&dir, "players.yaml");
        assert_eq!(
            file.read(|data| data.get("name").cloned()).as_deref(),
            Some("Kitchen")
        );
        assert_eq!(mode(&target), 0o600);
        file.update(|data| data.insert("name".into(), "Bath".into()))
            .unwrap();
        assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read_to_string(target).unwrap(), "name: Kitchen\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readable_mqtt_settings_survive_a_failed_permission_change() {
        let dir = scratch("mqtt-permission-denied");
        let path = dir.join("mqtt.yaml");
        std::fs::write(&path, "password: sample\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let file =
            YamlFile::<BTreeMap<String, String>>::load_private_with(&dir, "mqtt.yaml", |_| {
                Err(std::io::ErrorKind::PermissionDenied.into())
            });
        assert_eq!(file.read(|data| data["password"].clone()), "sample");
        file.update(|data| data.insert("host".into(), "broker.example".into()))
            .unwrap();
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ordinary_yaml_saves_follow_the_process_umask() {
        let dir = scratch("yaml-mode");
        let reference = dir.join("reference");
        std::fs::File::create(&reference).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let path = dir.join("devices.yaml");
        let file = YamlFile::<Devices>::load(&dir, "devices.yaml");
        file.update(|_| {}).unwrap();
        assert_eq!(mode(&path), mode(&reference));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        file.update(|_| {}).unwrap();
        assert_eq!(mode(&path), 0o600 & mode(&reference));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_linked_yaml_uses_the_targets_permissions() {
        let dir = scratch("linked-yaml-mode");
        let path = dir.join("devices.yaml");
        let target = dir.join("shared.yaml");
        let original = "card: original\n";
        std::fs::write(&target, original).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("shared.yaml", &path).unwrap();
        let reference = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o640)
            .open(dir.join("reference"))
            .unwrap();
        let file = YamlFile::<BTreeMap<String, String>>::load(&dir, "devices.yaml");
        file.update(|data| {
            assert_eq!(data["card"], "original");
            data.insert("card".into(), "saved".into());
        })
        .unwrap();
        let saved = std::fs::symlink_metadata(&path).unwrap();
        assert!(saved.is_file());
        assert_eq!(
            saved.permissions().mode() & 0o777,
            reference.metadata().unwrap().permissions().mode() & 0o777
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), "card: saved\n");
        assert_eq!(std::fs::read_to_string(target).unwrap(), original);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn documented_backup_is_private_before_tar_writes_any_data() {
        let dir = scratch("backup-mode");
        std::fs::create_dir(dir.join("mss-config")).unwrap();
        std::fs::write(dir.join("docker-compose.yml"), "sample").unwrap();
        let tar = dir.join("tar");
        std::fs::write(
            &tar,
            "#!/bin/sh\nstat -c %a \"$2\" > observed-mode\nexec /bin/tar \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(tar, std::fs::Permissions::from_mode(0o700)).unwrap();
        let guide = include_str!("../docs/guide.md");
        let command = guide
            .split_once("```bash\nsudo sh -eu -c '")
            .unwrap()
            .1
            .split_once("\n'\n```")
            .unwrap()
            .0;
        let output = std::process::Command::new("sh")
            .args(["-eu", "-c", command])
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let archive = dir.join(String::from_utf8_lossy(&output.stdout).trim());
        assert_eq!(
            std::fs::read_to_string(dir.join("observed-mode"))
                .unwrap()
                .trim(),
            "600"
        );
        assert_eq!(
            std::fs::metadata(archive).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn line_ins_of_the_csharp_version_are_read() {
        let text = "- identity_id: 5b0c2c3e-8f1f-4a57-9f55-0a4c5d1f7a11
  name: Vinyl
  device: alsa_input.usb
  server:
- identity_id: ../../players
  name: Tape
  device: alsa_input.pci
  server: ws://ma:8927/sendspin
";
        let mut entries: Vec<LineInConfig> = serde_yaml_ng::from_str(text).unwrap();
        assert!(normalize_line_ins(&mut entries));
        assert_eq!(
            entries[0].identity_id,
            "5b0c2c3e-8f1f-4a57-9f55-0a4c5d1f7a11"
        );
        assert_eq!(
            (entries[0].name.as_str(), &entries[0].server),
            ("Vinyl", &None)
        );
        assert_eq!(entries[1].identity_id.len(), 36);
        assert!(!entries[1].identity_id.contains('.'));
        assert_eq!(entries[1].server.as_deref(), Some("ws://ma:8927/sendspin"));
        assert!(!normalize_line_ins(&mut entries));
    }

    #[test]
    fn device_ids_keep_leading_zeros() {
        let dir = scratch("devices");
        std::fs::write(dir.join("devices.yaml"), DEVICES).unwrap();
        YamlFile::<Devices>::load(&dir, "devices.yaml")
            .update(|_| ())
            .unwrap();
        YamlFile::<Devices>::load(&dir, "devices.yaml").read(|devices| {
            let device = &devices["path_card3"];
            let ids = device.identifiers.as_ref().unwrap();
            assert_eq!(ids.serial.as_deref(), Some("0001"));
            assert_eq!(ids.vendor_id.as_deref(), Some("1235"));
            assert_eq!(ids.product_id.as_deref(), Some("0101"));
            assert_eq!(device.alias.as_deref(), Some("Büro"));
            assert!(device.hid_buttons.is_some());
        });
    }

    #[test]
    fn unreadable_file_is_not_overwritten() {
        let dir = scratch("broken");
        std::fs::write(dir.join("players.yaml"), "Bad: [").unwrap();
        let file = YamlFile::<Players>::load(&dir, "players.yaml");
        assert!(file.update(|players| players.clear()).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("players.yaml")).unwrap(),
            "Bad: ["
        );
    }

    #[test]
    fn old_players_are_migrated() {
        let mut players: Players = serde_yaml_ng::from_str(
            "Early: {name: Early, device: a, delay_ms: -120}
Late: {name: Late, device: b, delay_ms: 40, identity_id: ../../etc}
New: {name: New, device: c, delay_ms: -9, output_delay_ms: 20, identity_id: 3dc8a05f-407d-41e7-a5a9-ebe495beffbb}
Copy: {name: Copy, device: d, output_delay_ms: 0, identity_id: 3dc8a05f-407d-41e7-a5a9-ebe495beffbb}",
        )
        .unwrap();
        assert!(normalize(&mut players));
        assert_eq!(players["Early"].delay(), 120);
        assert_eq!(players["Late"].delay(), 0);
        assert_eq!(players["New"].delay(), 20);
        let ids: std::collections::HashSet<_> = players.values().map(|p| &p.identity_id).collect();
        assert_eq!(ids.len(), 4);
        assert!(ids.iter().all(|id| id.len() == 36 && !id.contains('.')));
        assert!(!normalize(&mut players));
    }

    #[test]
    fn old_and_unsupported_trigger_boards_survive() {
        let mut old: Triggers = serde_yaml_ng::from_str(
            "enabled: true
ftdi_serial_number: AQ02IRSH
channel_count: 4
triggers:
- channel: 2
  custom_sink_name: zone
",
        )
        .unwrap();
        assert!(normalize_triggers(&mut old));
        assert_eq!(old.boards[0].board_id, "AQ02IRSH");
        assert_eq!(old.boards[0].channel_count, 4);
        assert_eq!(old.boards[0].trigger(2).custom_sink_names, ["zone"]);

        let gpio = "enabled: true
boards:
- board_id: GPIO:1234
  board_type: Gpio
  channel_count: 2
  startup_behavior: AllOn
  gpio:
    lines: [17, 27]
    active_low: true
";
        let mut read: Triggers = serde_yaml_ng::from_str(gpio).unwrap();
        assert!(!normalize_triggers(&mut read));
        let text = serde_yaml_ng::to_string(&read).unwrap();
        let again: Triggers = serde_yaml_ng::from_str(&text).unwrap();
        assert!(again.boards[0].board_type == BoardType::Gpio);
        assert!(again.boards[0].startup_behavior == Behavior::AllOn);
        let gpio = again.boards[0].gpio.as_ref().unwrap();
        assert_eq!(
            (&gpio.lines[..], gpio.active_low),
            (&[17, 27][..], Some(true))
        );
    }
}
