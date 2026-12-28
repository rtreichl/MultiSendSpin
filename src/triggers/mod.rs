//! Switches amplifiers with relay boards while music plays.
//!
//! Everything only changes which channels should be on. `apply` brings the boards in line with that,
//! so a board that was unplugged gets its relays back without anybody asking.

mod ftdi;
mod gpio;
mod hid;
mod serial;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use nusb::MaybeFuture;
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::config::{
    self, Behavior, BoardConfig, BoardType, GpioSettings, TriggerConfig, Triggers as Saved,
    YamlFile,
};
use crate::error::{Error, Result};
use crate::signalr::Hub;

/// How often boards are looked for. USB events do not reach a container.
const INTERVAL: Duration = Duration::from_secs(2);

/// Between two attempts to correct a relay that reads back wrongly. Each one can take a second.
const LONGEST_PAUSE: Duration = Duration::from_secs(60);

/// A relay board that is plugged in.
#[derive(Clone)]
struct Found {
    id: String,
    /// Names the USB port. Boards that were set up by port keep this id.
    port_id: Option<String>,
    kind: BoardType,
    serial: Option<String>,
    description: String,
    channels: u8,
    channels_known: bool,
    usb_path: Option<String>,
    path_based: bool,
    access_error: Option<String>,
    /// Different after every plugging.
    plugged: String,
    port: Port,
    /// The id by USB port, if old settings can know the board under another one.
    lasting: Option<String>,
}

/// Where the relays of a board are switched.
#[derive(Clone)]
enum Port {
    /// Nowhere, for simulated boards.
    None,
    Ftdi(nusb::DeviceInfo),
    Hid(nusb::DeviceInfo),
    Serial(PathBuf, BoardType),
    Gpio(GpioSettings),
    #[cfg(test)]
    Test(Arc<Mutex<tests::TestRelay>>),
}

impl Port {
    fn open(&self) -> std::result::Result<Option<Box<dyn Driver>>, String> {
        Ok(match self {
            Self::None => None,
            Self::Ftdi(device) => Some(Box::new(ftdi::Link::open(device)?)),
            Self::Hid(device) => Some(Box::new(hid::Link::open(device)?)),
            Self::Serial(file, kind) => Some(Box::new(serial::Link::open(file, *kind)?)),
            Self::Gpio(settings) => Some(Box::new(gpio::Link::open(settings)?)),
            #[cfg(test)]
            Self::Test(relay) => Some(Box::new(relay.clone())),
        })
    }
}

/// Switches the relays of one kind of board.
trait Driver: Send {
    /// Bit 0 is channel 1. `changed` holds the channels that may differ from the last call.
    /// An error means that the board has to be opened again, a warning that it may be wrong.
    fn set(
        &mut self,
        channel_count: u8,
        wanted: u16,
        changed: u16,
    ) -> std::result::Result<Option<String>, String>;
}

fn every_channel(count: u8) -> u16 {
    ((1_u32 << count) - 1) as u16
}

/// The program needs this file to talk to a USB device.
fn usb_access_error(device: &nusb::DeviceInfo) -> Option<String> {
    let (bus, address) = (device.busnum(), device.device_address());
    let file = format!("/dev/bus/usb/{bus:03}/{address:03}");
    let access = std::fs::File::options().read(true).write(true).open(&file);
    access.err().map(|error| format!("{file}: {error}"))
}

enum Hardware {
    Usb,
    /// The second value counts the searches.
    Mock(Mutex<Vec<Found>>, AtomicU32),
}

impl Hardware {
    /// The boards that are plugged in, under the ids that the settings use for them. Without
    /// `search`, serial boards that are not set up are left out.
    fn list(
        &self,
        boards: &[BoardConfig],
        search: bool,
    ) -> std::result::Result<Vec<Found>, String> {
        let mut found = match self {
            Self::Usb => {
                let devices: Vec<_> = nusb::list_devices()
                    .wait()
                    .map_err(|error| format!("USB devices cannot be listed: {error}"))?
                    .collect();
                let mut found = ftdi::find(&devices);
                found.extend(hid::find(&devices, boards));
                found.extend(serial::find(boards, search));
                found
            }
            Self::Mock(boards, searches) => {
                searches.fetch_add(search.into(), Ordering::Relaxed);
                boards.lock().clone()
            }
        };
        let configured = |id: &str| boards.iter().any(|board| board.board_id == id);
        for board in &mut found {
            if let Some(port) = board.port_id.as_ref().filter(|id| configured(id)) {
                board.id.clone_from(port);
                board.path_based = true;
            } else if let Some(serial) = board.serial.as_ref().filter(|id| configured(id)) {
                // Old versions used the plain serial number.
                if !board.path_based {
                    board.id.clone_from(serial);
                }
            }
        }
        Ok(found)
    }
}

/// Why a board did not take a command.
struct Failure {
    message: String,
    /// Whether the relays may have switched anyway.
    reached: bool,
}

impl Failure {
    fn before(message: String) -> Self {
        Self {
            message,
            reached: false,
        }
    }

    fn during(message: String) -> Self {
        Self {
            message,
            reached: true,
        }
    }
}

/// An open board.
struct Link {
    /// None for virtual and simulated boards.
    driver: Option<Box<dyn Driver>>,
    plugged: String,
    channel_count: u8,
    written: u16,
    /// The board took the last command but reads back something else.
    warning: Option<String>,
    /// What was asked for last. While there is a warning it is tried again, less and less often.
    requested: (u8, u16),
    retry_at: Instant,
    pause: Duration,
}

impl Link {
    fn open(
        port: &Port,
        plugged: &str,
        channel_count: u8,
        wanted: u16,
        now: Instant,
    ) -> std::result::Result<Self, Failure> {
        let mut link = Self {
            driver: port.open().map_err(Failure::before)?,
            plugged: plugged.into(),
            channel_count,
            written: wanted,
            warning: None,
            requested: (channel_count, wanted),
            retry_at: now + INTERVAL,
            pause: INTERVAL,
        };
        link.write(channel_count, wanted, every_channel(channel_count))
            .map_err(Failure::during)?;
        Ok(link)
    }

    fn set(
        &mut self,
        channel_count: u8,
        wanted: u16,
        now: Instant,
        closing: bool,
    ) -> std::result::Result<(), String> {
        if self.requested == (channel_count, wanted) {
            if self.warning.is_none() || (now < self.retry_at && !closing) {
                return Ok(());
            }
            self.pause = (self.pause * 2).min(LONGEST_PAUSE);
        } else {
            self.requested = (channel_count, wanted);
            self.pause = INTERVAL;
        }
        self.retry_at = now + self.pause;
        if channel_count != self.channel_count {
            // Include dropped channels until readback confirms that they are off.
            let covered = self.channel_count.max(channel_count);
            self.write(covered, wanted, every_channel(covered))?;
            if self.warning.is_none() && channel_count < covered {
                // An FTDI board may use other pins now.
                self.write(channel_count, wanted, every_channel(channel_count))?;
            }
        } else if self.warning.is_some() {
            // Readback disagreed. Retry the full mask without resetting the controller.
            self.write(channel_count, wanted, every_channel(channel_count))?;
        } else if wanted != self.written {
            self.write(channel_count, wanted, wanted ^ self.written)?;
        }
        Ok(())
    }

    fn write(
        &mut self,
        channel_count: u8,
        wanted: u16,
        changed: u16,
    ) -> std::result::Result<(), String> {
        if let Some(driver) = &mut self.driver {
            self.warning = driver.set(channel_count, wanted, changed)?;
        }
        (self.channel_count, self.written) = (channel_count, wanted);
        Ok(())
    }

    fn turn_off(&mut self) -> std::result::Result<(), String> {
        self.requested = (self.channel_count, 0);
        self.write(self.channel_count, 0, every_channel(self.channel_count))?;
        self.warning.clone().map_or(Ok(()), Err)
    }
}

#[derive(Clone, Default)]
struct Channel {
    /// Whether the relay should be on.
    on: bool,
    /// Whether playback or the override wants it on. A manual test does not change this.
    active: bool,
    overridden: bool,
    players: BTreeSet<String>,
    on_at: Option<Instant>,
    off_at: Option<Instant>,
    last_activated: Option<String>,
}

impl Channel {
    fn activate(&mut self) {
        self.on_at = None;
        self.off_at = None;
        self.on = true;
        self.active = true;
        self.last_activated = Some(jiff::Timestamp::now().to_string());
    }

    fn deactivate(&mut self) {
        self.on_at = None;
        self.off_at = None;
        self.on = false;
        self.active = false;
    }

    /// Switches off after the delay, if playback had switched it on.
    fn release(&mut self, config: &TriggerConfig, now: Instant) {
        self.on_at = None;
        if self.active {
            if config.off_delay_seconds == 0 {
                self.deactivate();
            } else {
                self.off_at = Some(now + Duration::from_secs(config.off_delay_seconds.into()));
            }
        }
    }

    /// Only a player that starts or the last one that stops changes the relay.
    fn follow(&mut self, players: BTreeSet<String>, config: &TriggerConfig, now: Instant) {
        let started = players.difference(&self.players).next().is_some();
        let stopped = players.is_empty() && !self.players.is_empty();
        self.players = players;
        if self.overridden {
            return;
        }
        if started {
            self.off_at = None;
            if self.active || config.on_delay_seconds == 0.0 {
                self.activate();
            } else if self.on_at.is_none() {
                self.on_at = Some(
                    now + Duration::try_from_secs_f64(config.on_delay_seconds).unwrap_or_default(),
                );
            }
        } else if stopped {
            self.release(config, now);
        }
    }

    fn expire(&mut self, now: Instant) {
        if self.on_at.is_some_and(|at| at <= now) {
            self.activate();
        }
        if self.off_at.is_some_and(|at| at <= now) {
            self.deactivate();
        }
    }
}

#[derive(Default)]
struct Board {
    channels: [Channel; 16],
    connected: bool,
    /// Whether it was ever open, to tell a return from the first time.
    known: bool,
    /// An energized relay may persist after the connection to the board is lost.
    may_be_on: bool,
    confirmed: Option<u16>,
    error: Option<String>,
    serial: Option<String>,
    usb_path: Option<String>,
    path_based: bool,
    /// Which device did not answer although it has the port name of this board.
    stranger: Option<String>,
}

impl Board {
    fn new(startup: Behavior) -> Self {
        let mut board = Self::default();
        // shortcut: NoChange also starts with all relays off like the C# version, read the pins
        // before the chip is reset if somebody needs it.
        for channel in &mut board.channels {
            channel.on = startup == Behavior::AllOn;
        }
        board
    }

    fn wanted(&self, channel_count: u8) -> u16 {
        (0..usize::from(channel_count))
            .filter(|index| self.channels[*index].on)
            .fold(0, |bits, index| bits | 1 << index)
    }
}

#[derive(Default)]
struct State {
    boards: HashMap<String, Board>,
    /// Player and sink of everything that plays right now.
    playing: Vec<(String, String)>,
    /// Set at the end of the program, when playback no longer counts.
    closing: bool,
}

pub struct Triggers {
    saved: YamlFile<Saved>,
    hardware: Hardware,
    state: Mutex<State>,
    /// Held while boards are used, which can take seconds. Locked before `state`, never after it.
    links: Mutex<HashMap<String, Link>>,
    wake: Notify,
}

/// What a board can be changed to. Missing values stay as they are.
#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BoardChange {
    display_name: Option<String>,
    channel_count: Option<u8>,
    pins_in_order: Option<bool>,
    startup_behavior: Option<Behavior>,
    shutdown_behavior: Option<Behavior>,
}

impl Triggers {
    pub fn new(dir: &Path, mock: bool) -> Self {
        let saved = YamlFile::<Saved>::load(dir, "triggers.yaml");
        if saved.read(|config| config::normalize_triggers(&mut config.clone())) {
            if let Err(error) = saved.update(config::normalize_triggers) {
                tracing::error!("{error}");
            }
        }
        let triggers = Self {
            hardware: if mock {
                Hardware::Mock(Mutex::new(mock_boards()), AtomicU32::new(0))
            } else {
                Hardware::Usb
            },
            state: Mutex::default(),
            links: Mutex::default(),
            wake: Notify::new(),
            saved,
        };
        triggers.start_boards();
        triggers
    }

    /// Prepares every board with its startup behavior.
    fn start_boards(&self) {
        let config = self.saved.read(Clone::clone);
        let mut state = self.state.lock();
        if config.enabled {
            for board in &config.boards {
                state
                    .boards
                    .entry(board.board_id.clone())
                    .or_insert_with(|| Board::new(board.startup_behavior));
            }
        }
    }

    /// Watches the timers and the boards until the program ends.
    pub async fn run(self: &Arc<Self>, hub: &Hub) {
        loop {
            for (id, name) in self.apply().await {
                let message = format!("Relay board '{name}' reconnected");
                hub.send(
                    "TriggerBoardReconnected",
                    &[json!({ "boardId": id, "message": message })],
                );
            }
            let next = Instant::now() + INTERVAL;
            let timer = {
                let state = self.state.lock();
                let channels = state.boards.values().flat_map(|board| &board.channels);
                channels.flat_map(|c| [c.on_at, c.off_at]).flatten().min()
            };
            tokio::select! {
                () = self.wake.notified() => {}
                () = tokio::time::sleep_until(timer.map_or(next, |timer| timer.min(next))) => {}
            }
        }
    }

    /// Brings the boards in line with what is wanted. Returns id and name of boards that came back.
    async fn apply(self: &Arc<Self>) -> Vec<(String, String)> {
        // On its own thread it also finishes when nobody waits for the result any more.
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.apply_now(Instant::now()))
            .await
            .unwrap_or_else(|error| {
                tracing::error!("Switching relays failed: {error}");
                Vec::new()
            })
    }

    fn apply_now(&self, now: Instant) -> Vec<(String, String)> {
        let mut links = self.links.lock();
        let config = self.saved.read(Clone::clone);
        let boards = if config.enabled {
            config.boards
        } else {
            Vec::new()
        };
        let closing = {
            let mut state = self.state.lock();
            for board in state.boards.values_mut() {
                board.channels.iter_mut().for_each(|c| c.expire(now));
            }
            state.closing
        };
        if boards.is_empty() {
            return Vec::new();
        }
        let found = self.hardware.list(&boards, false);
        let mut jobs = Vec::new();
        for board in &boards {
            let id = &board.board_id;
            let Some((wanted, stranger)) = self.state.lock().boards.get(id).map(|state| {
                let wanted = state.wanted(board.channel_count);
                (wanted, state.stranger.clone())
            }) else {
                continue;
            };
            let device = match &found {
                Ok(found) => found.iter().find(|device| device.id == *id),
                Err(_) => None,
            };
            // Settings of the C# version name the serial port, and any device can have that name.
            let lasting = device
                .and_then(|device| device.lasting.clone())
                .filter(|new| boards.iter().all(|board| board.board_id != *new));
            let plugged = device.map(|device| &device.plugged);
            if lasting.is_some() && stranger.is_some() && stranger.as_ref() == plugged {
                continue;
            }
            let link = links.remove(id);
            let port = match (device, board.board_type, &board.gpio, &self.hardware) {
                (Some(device), ..) => Ok((device.port.clone(), device.plugged.as_str())),
                (_, BoardType::Virtual, ..) => Ok((Port::None, "")),
                (_, BoardType::Gpio, Some(_), Hardware::Mock(..)) => Ok((Port::None, "")),
                (_, BoardType::Gpio, Some(gpio), _) => Ok((Port::Gpio(gpio.clone()), "")),
                (_, BoardType::Gpio, None, _) => Err("The GPIO lines are missing.".into()),
                _ => Err(match &found {
                    Err(error) => error.clone(),
                    Ok(_) => "The relay board is not plugged in.".into(),
                }),
            };
            let switch = move || {
                let (port, plugged) = port.map_err(Failure::before)?;
                match link.filter(|link| link.plugged == plugged) {
                    Some(mut link) => link
                        .set(board.driven_channels(), wanted, now, closing)
                        .map(|()| link)
                        .map_err(Failure::during),
                    None => Link::open(&port, plugged, board.driven_channels(), wanted, now),
                }
            };
            jobs.push((board, device, lasting, wanted, switch));
        }
        // At the same time, because some boards need a second and the program has to end soon.
        let done: Vec<_> = std::thread::scope(|scope| {
            let start = |(board, device, lasting, wanted, switch)| {
                (board, device, lasting, wanted, scope.spawn(switch))
            };
            let started: Vec<_> = jobs.into_iter().map(start).collect();
            let finish = |(board, device, lasting, wanted, thread)| {
                let thread: std::thread::ScopedJoinHandle<_> = thread;
                let failed = |_| Err(Failure::during("Switching the relays failed.".into()));
                (
                    board,
                    device,
                    lasting,
                    wanted,
                    thread.join().unwrap_or_else(failed),
                )
            };
            started.into_iter().map(finish).collect()
        });
        let mut returned = Vec::new();
        let mut moved = Vec::new();
        for (board, device, lasting, wanted, result) in done {
            let id = &board.board_id;
            let mut state = self.state.lock();
            let Some(state) = state.boards.get_mut(id) else {
                continue;
            };
            if let Some(device) = device {
                state.serial.clone_from(&device.serial);
                state.usb_path.clone_from(&device.usb_path);
                state.path_based = device.path_based;
            }
            let name = board.display_name.as_ref().unwrap_or(id);
            match result {
                Ok(link) => {
                    if !state.connected {
                        tracing::info!("Relay board '{name}' connected, relays {wanted:#b}");
                        if state.known {
                            returned.push((id.clone(), name.clone()));
                        }
                    }
                    state.connected = true;
                    state.known = true;
                    state.may_be_on = link.written != 0 || link.warning.is_some();
                    state.confirmed = link.warning.is_none().then_some(link.written);
                    if let Some(lasting) = lasting {
                        moved.push((id.clone(), lasting));
                    }
                    if link.warning.is_some() && link.warning != state.error {
                        tracing::warn!(
                            "Relay board '{name}': {}",
                            link.warning.as_deref().unwrap_or_default()
                        );
                    }
                    state.error.clone_from(&link.warning);
                    links.insert(id.clone(), link);
                }
                Err(Failure {
                    message: error,
                    reached,
                }) => {
                    // It is tried again every few seconds, one message is enough.
                    if state.error.as_ref() != Some(&error) {
                        tracing::warn!("Relay board '{name}': {error}");
                    }
                    state.connected = false;
                    state.confirmed = None;
                    state.may_be_on |= reached;
                    state.error = Some(error);
                    state.stranger = lasting.and(device.map(|device| device.plugged.clone()));
                }
            }
        }
        for (old, new) in moved {
            self.rename(&mut links, &old, &new);
        }
        returned
    }

    /// Ties a board that is saved under the name of its serial port to its USB port.
    fn rename(&self, links: &mut HashMap<String, Link>, old: &str, new: &str) {
        let saved = self.saved.update(|config| {
            if config.boards.iter().any(|board| board.board_id == new) {
                return false;
            }
            let board = config.boards.iter_mut().find(|b| b.board_id == old);
            board.map(|board| board.board_id = new.into()).is_some()
        });
        match saved {
            Ok(true) => {
                if let Some(link) = links.remove(old) {
                    links.insert(new.into(), link);
                }
                let boards = &mut self.state.lock().boards;
                if let Some(board) = boards.remove(old) {
                    boards.insert(new.into(), board);
                }
                tracing::info!("Relay board '{old}' is now '{new}', named after its USB port");
            }
            Ok(false) => {}
            Err(error) => tracing::error!("{error}"),
        }
    }

    /// Takes over what plays right now, as pairs of player and sink.
    pub fn sync(&self, playing: Vec<(String, String)>) {
        self.state.lock().playing = playing;
        self.follow_players();
        self.wake.notify_one();
    }

    fn follow_players(&self) {
        let config = self.saved.read(Clone::clone);
        let now = Instant::now();
        let state = &mut *self.state.lock();
        if state.closing {
            return;
        }
        for board in &config.boards {
            let Some(channels) = state.boards.get_mut(&board.board_id) else {
                continue;
            };
            for (channel, number) in channels.channels.iter_mut().zip(1..=board.channel_count) {
                let trigger = board.trigger(number);
                let players = state
                    .playing
                    .iter()
                    .filter(|(_, sink)| {
                        let mut names = trigger.custom_sink_names.iter();
                        names.any(|name| name.eq_ignore_ascii_case(sink))
                    })
                    .map(|(player, _)| player.clone())
                    .collect();
                channel.follow(players, &trigger, now);
            }
        }
    }

    /// A sink got a new name, for example after its card was plugged in again.
    pub fn rename_sinks(&self, renamed: &[(String, String)]) {
        let new_name = |name: &str| renamed.iter().find(|(old, _)| old == name);
        let affected = self.saved.read(|config| {
            let mut triggers = config.boards.iter().flat_map(|board| &board.triggers);
            triggers.any(|t| t.custom_sink_names.iter().any(|n| new_name(n).is_some()))
        });
        if !affected {
            return;
        }
        let result = self.saved.update(|config| {
            for trigger in config.boards.iter_mut().flat_map(|b| &mut b.triggers) {
                for name in &mut trigger.custom_sink_names {
                    if let Some((_, new)) = new_name(name) {
                        name.clone_from(new);
                    }
                }
            }
        });
        if let Err(error) = result {
            tracing::error!("{error}");
        }
    }

    pub async fn set_enabled(self: &Arc<Self>, enabled: bool) -> Result<()> {
        if enabled {
            let this = self.clone();
            tokio::task::spawn_blocking(move || {
                let _links = this.links.lock();
                this.saved.update(|config| config.enabled = true)?;
                this.start_boards();
                Ok::<_, Error>(())
            })
            .await
            .map_err(|error| Error::internal(error.to_string()))??;
            self.follow_players();
            self.changed().await;
        } else {
            self.deactivate(None).await?;
        }
        tracing::info!("Relays {}", if enabled { "enabled" } else { "disabled" });
        Ok(())
    }

    /// Switches the relays now and lets `run` look at the timers again.
    async fn changed(self: &Arc<Self>) {
        self.apply().await;
        self.wake.notify_one();
    }

    pub async fn add(
        self: &Arc<Self>,
        id: Option<String>,
        name: Option<String>,
        kind: BoardType,
        channel_count: u8,
        pins_in_order: bool,
        gpio: Option<GpioSettings>,
    ) -> Result<String> {
        // The C# version recognizes such a board by its lines.
        let kind = match kind {
            BoardType::Unknown if gpio.is_some() => BoardType::Gpio,
            kind => kind,
        };
        let mut id = match id.filter(|id| !id.trim().is_empty() && kind != BoardType::Gpio) {
            Some(id) => id,
            None if kind == BoardType::Virtual => {
                format!("VIRTUAL:{}", &config::new_id()[..8])
            }
            None if kind == BoardType::Gpio => format!("GPIO:{}", &config::new_id()[..8]),
            None => return Err(Error::bad_request("Board ID is required")),
        };
        let gpio = gpio.filter(|_| kind == BoardType::Gpio);
        let channel_count = if kind == BoardType::Gpio {
            let gpio = gpio
                .as_ref()
                .ok_or_else(|| Error::bad_request("Enter 1 to 16 GPIO lines, one per channel."))?;
            gpio::check(gpio).map_err(Error::bad_request)?;
            gpio.lines.len() as u8
        } else {
            valid_count(kind, channel_count)?;
            channel_count
        };
        let mut board = BoardConfig {
            board_id: id.clone(),
            display_name: name.filter(|name| !name.trim().is_empty()),
            board_type: kind,
            channel_count,
            pins_in_order,
            gpio,
            ..BoardConfig::default()
        };
        if !matches!(kind, BoardType::Virtual | BoardType::Gpio) {
            // Known to the search it is found without asking other devices what they are.
            let found = self.list(Some(board.clone()), false).await?;
            let device = found.into_iter().find(|device| device.id == id);
            if let Some(device) = device {
                if let Some(lasting) = device.lasting.clone() {
                    board.board_id.clone_from(&lasting);
                    id = lasting;
                }
                valid_count(device.kind, channel_count)?;
                board.board_type = device.kind;
                board.usb_path = device.usb_path;
            }
        }
        board.pins_in_order &= board.board_type == BoardType::Ftdi;
        self.saved.update(|config| {
            if config.boards.iter().any(|board| board.board_id == id) {
                return Err(Error::conflict(format!("Board '{id}' already exists")));
            }
            let mut others = config.boards.iter().filter_map(|board| board.gpio.as_ref());
            if board.gpio.as_ref().is_some_and(|gpio| {
                others.any(|other| other.lines.iter().any(|line| gpio.lines.contains(line)))
            }) {
                return Err(Error::bad_request(
                    "A GPIO line is already assigned to another board.",
                ));
            }
            config.boards.push(board);
            Ok(())
        })??;
        tracing::info!("Relay board '{id}' added");
        self.start_boards();
        self.changed().await;
        Ok(id)
    }

    pub async fn change(self: &Arc<Self>, id: &str, mut change: BoardChange) -> Result<()> {
        let kind = self.board(id)?.board_type;
        if kind == BoardType::Gpio {
            // It has as many channels as lines.
            change.channel_count = None;
        }
        if let Some(count) = change.channel_count {
            valid_count(kind, count)?;
        }
        self.saved.update(|config| {
            if let Some(board) = config.boards.iter_mut().find(|b| b.board_id == id) {
                if let Some(name) = change.display_name {
                    board.display_name = Some(name).filter(|name| !name.trim().is_empty());
                }
                if let Some(count) = change.channel_count {
                    board.channel_count = count;
                    board.triggers.retain(|trigger| trigger.channel <= count);
                }
                board.pins_in_order =
                    change.pins_in_order.unwrap_or(board.pins_in_order) && kind == BoardType::Ftdi;
                board.startup_behavior = change.startup_behavior.unwrap_or(board.startup_behavior);
                board.shutdown_behavior =
                    change.shutdown_behavior.unwrap_or(board.shutdown_behavior);
            }
        })?;
        if let Some(count) = change.channel_count {
            if let Some(board) = self.state.lock().boards.get_mut(id) {
                // Channels that no longer exist must not come back switched on.
                board.channels[usize::from(count)..].fill(Channel::default());
            }
        }
        self.changed().await;
        Ok(())
    }

    pub async fn remove(self: &Arc<Self>, id: &str) -> Result<()> {
        self.deactivate(Some(id.to_string())).await?;
        tracing::info!("Relay board '{id}' removed");
        Ok(())
    }

    /// Switches everything off before a board is forgotten or the relays are disabled. A board that
    /// is missing or cannot confirm it does not stand in the way, one that refuses it does.
    async fn deactivate(self: &Arc<Self>, id: Option<String>) -> Result<()> {
        let this = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            let mut links = this.links.lock();
            let config = this.saved.read(Clone::clone);
            let targets: Vec<_> = config
                .boards
                .iter()
                .filter(|board| id.as_ref().is_none_or(|id| id == &board.board_id))
                .collect();
            if let Some(id) = &id {
                if targets.is_empty() {
                    return Err(Error::not_found(format!("Board '{id}' not found")));
                }
            }
            for board in &targets {
                let id = &board.board_id;
                let may_be_on = this
                    .state
                    .lock()
                    .boards
                    .get(id)
                    .is_some_and(|board| board.may_be_on);
                if !may_be_on {
                    continue;
                }
                let result = this.turn_off(board, &config.boards, &mut links);
                if let Some(state) = this.state.lock().boards.get_mut(id) {
                    let confirmed = matches!(result, Ok(None));
                    state.confirmed = confirmed.then_some(0);
                    state.may_be_on = !confirmed;
                    if let Err(error) = &result {
                        state.connected = false;
                        state.error = Some(error.clone());
                    }
                }
                match result {
                    Ok(None) => {}
                    Ok(Some(warning)) => {
                        tracing::warn!("Relay board '{id}' may still have relays on: {warning}");
                    }
                    Err(error) => {
                        return Err(Error::internal(format!(
                            "Relay board '{id}' could not be switched off: {error}"
                        )))
                    }
                }
            }
            this.saved.update(|config| match &id {
                Some(id) => config.boards.retain(|board| &board.board_id != id),
                None => config.enabled = false,
            })?;
            let mut state = this.state.lock();
            if let Some(id) = &id {
                links.remove(id);
                state.boards.remove(id);
            } else {
                links.clear();
                state.boards.clear();
            }
            Ok(())
        })
        .await;
        self.wake.notify_one();
        result.map_err(|error| Error::internal(error.to_string()))?
    }

    /// A warning means that the board is missing, or that it took the command but reads back
    /// something else.
    fn turn_off(
        &self,
        board: &BoardConfig,
        boards: &[BoardConfig],
        links: &mut HashMap<String, Link>,
    ) -> std::result::Result<Option<String>, String> {
        let id = &board.board_id;
        let mut channel_count = board.driven_channels();
        if let Some(link) = links.get_mut(id) {
            match link.turn_off() {
                Ok(()) => return Ok(None),
                Err(error) => {
                    tracing::warn!("Relay board '{id}': {error}. Reopening to switch it off.")
                }
            }
            channel_count = channel_count.max(link.channel_count);
            links.remove(id);
        }
        let (port, plugged) = match (&self.hardware, board.board_type, &board.gpio) {
            (Hardware::Mock(..), BoardType::Gpio, _) | (_, BoardType::Virtual, _) => {
                (Port::None, String::new())
            }
            (_, BoardType::Gpio, Some(gpio)) => (Port::Gpio(gpio.clone()), String::new()),
            _ => {
                let mut found = self.hardware.list(boards, false)?.into_iter();
                let Some(device) = found.find(|device| device.id == *id) else {
                    return Ok(Some("The relay board is not plugged in.".into()));
                };
                (device.port, device.plugged)
            }
        };
        let link = Link::open(&port, &plugged, channel_count, 0, Instant::now())
            .map_err(|failure| failure.message)?;
        let warning = link.warning.clone();
        links.insert(id.clone(), link);
        Ok(warning)
    }

    /// Opens the board again and gives it the relays it had.
    pub async fn reconnect(self: &Arc<Self>, id: &str) -> Result<()> {
        self.board(id)?;
        let (this, board) = (self.clone(), id.to_string());
        // The lock can be held for seconds by a board that does not answer.
        let closed = tokio::task::spawn_blocking(move || this.links.lock().remove(&board));
        drop(closed.await);
        if let Some(board) = self.state.lock().boards.get_mut(id) {
            board.stranger = None;
        }
        self.changed().await;
        Ok(())
    }

    pub async fn configure(
        self: &Arc<Self>,
        id: &str,
        channel: u8,
        change: impl FnOnce(&mut TriggerConfig),
    ) -> Result<()> {
        self.channel(id, channel)?;
        let mut unassigned = false;
        self.saved.update(|config| {
            if let Some(board) = config.boards.iter_mut().find(|b| b.board_id == id) {
                let mut trigger = board.trigger(channel);
                board.triggers.retain(|trigger| trigger.channel != channel);
                change(&mut trigger);
                trigger.channel = channel;
                unassigned = trigger.custom_sink_names.is_empty();
                board.triggers.push(trigger);
                board.triggers.sort_by_key(|trigger| trigger.channel);
            }
        })?;
        self.follow_players();
        if unassigned {
            if let Some(board) = self.state.lock().boards.get_mut(id) {
                let state = &mut board.channels[usize::from(channel) - 1];
                // Only what playback switched on. A relay that is held on by hand stays.
                if state.active && !state.overridden {
                    state.deactivate();
                }
            }
        }
        self.changed().await;
        Ok(())
    }

    /// Switches a relay by hand. Playback takes over again with the next start or stop.
    pub async fn test(self: &Arc<Self>, id: &str, channel: u8, on: bool) -> Result<()> {
        self.connected_channel(id, channel, |state| {
            if state.on_at.take().is_some() {
                state.active = on;
            }
            if on {
                state.off_at = None;
            }
            state.on = on;
        })?;
        self.changed().await;
        let error = {
            let state = self.state.lock();
            state.boards.get(id).and_then(|board| board.error.clone())
        };
        if let Some(error) = error {
            return Err(Error::internal(error));
        }
        tracing::info!(
            "Relay {channel} of board '{id}' switched {} by hand",
            if on { "on" } else { "off" }
        );
        Ok(())
    }

    /// Holds a relay on, whatever plays. The last call counts, in whatever order the results are
    /// awaited. They only switch the relay.
    pub fn hold(
        self: &Arc<Self>,
        id: &str,
        channel: u8,
        on: bool,
    ) -> Result<impl std::future::Future<Output = ()>> {
        let trigger = self.board(id)?.trigger(channel);
        self.connected_channel(id, channel, |state| {
            if on {
                state.overridden = true;
                state.activate();
            } else if std::mem::take(&mut state.overridden) {
                if state.players.is_empty() {
                    state.release(&trigger, Instant::now());
                } else {
                    state.activate();
                }
            }
        })?;
        tracing::info!(
            "Relay {channel} of board '{id}' is {}",
            if on { "held on" } else { "released" }
        );
        let this = self.clone();
        Ok(async move { this.changed().await })
    }

    fn connected_channel(
        &self,
        id: &str,
        channel: u8,
        act: impl FnOnce(&mut Channel),
    ) -> Result<()> {
        self.channel(id, channel)?;
        let mut state = self.state.lock();
        match state.boards.get_mut(id).filter(|board| board.connected) {
            Some(board) => act(&mut board.channels[usize::from(channel) - 1]),
            None => return Err(Error::bad_request("Board not connected")),
        }
        Ok(())
    }

    fn board(&self, id: &str) -> Result<BoardConfig> {
        self.saved
            .read(|config| config.boards.iter().find(|b| b.board_id == id).cloned())
            .ok_or_else(|| Error::not_found(format!("Board '{id}' not found")))
    }

    fn channel(&self, id: &str, channel: u8) -> Result<()> {
        let count = self.board(id)?.channel_count;
        if (1..=count).contains(&channel) {
            Ok(())
        } else {
            Err(Error::bad_request(format!(
                "Channel must be between 1 and {count}"
            )))
        }
    }

    /// Leaves the relays as the settings of each board ask for.
    pub async fn shutdown(self: &Arc<Self>) {
        let config = self.saved.read(Clone::clone);
        {
            let mut state = self.state.lock();
            state.closing = true;
            for board in &config.boards {
                let Some(state) = state.boards.get_mut(&board.board_id) else {
                    continue;
                };
                for channel in &mut state.channels {
                    channel.on_at = None;
                    channel.off_at = None;
                    match board.shutdown_behavior {
                        Behavior::AllOff => channel.on = false,
                        Behavior::AllOn => channel.on = true,
                        Behavior::NoChange => {}
                    }
                }
            }
        }
        if tokio::time::timeout(Duration::from_secs(5), self.apply())
            .await
            .is_err()
        {
            tracing::warn!("The relay boards did not answer in time");
        }
    }

    pub fn status(&self, sink_name: impl Fn(&str) -> String) -> Value {
        let config = self.saved.read(Clone::clone);
        let boards: Vec<_> = config
            .boards
            .iter()
            .map(|board| self.view(board, config.enabled, &sink_name))
            .collect();
        let channels: u32 = config
            .boards
            .iter()
            .map(|b| u32::from(b.channel_count))
            .sum();
        json!({ "enabled": config.enabled, "boards": boards, "totalChannels": channels })
    }

    pub fn board_status(&self, id: &str, sink_name: impl Fn(&str) -> String) -> Result<Value> {
        let board = self.board(id)?;
        Ok(self.view(&board, self.saved.read(|config| config.enabled), &sink_name))
    }

    fn view(&self, board: &BoardConfig, enabled: bool, name: &impl Fn(&str) -> String) -> Value {
        let state = self.state.lock();
        let off = Board::default();
        let state = state.boards.get(&board.board_id).unwrap_or(&off);
        let now = Instant::now();
        let channels = (1..=board.channel_count).zip(&state.channels);
        let triggers: Vec<_> = channels
            .map(|(number, channel)| {
                let trigger = board.trigger(number);
                let names = &trigger.custom_sink_names;
                json!({
                    "channel": number,
                    "customSinkNames": names,
                    "customSinkDisplayNames": names.iter().map(|n| name(n)).collect::<Vec<_>>(),
                    "offDelaySeconds": trigger.off_delay_seconds,
                    "onDelaySeconds": trigger.on_delay_seconds,
                    "zoneName": trigger.zone_name,
                    "relayState": match state.confirmed {
                        Some(mask) if mask & (1 << (number - 1)) != 0 => "On",
                        Some(_) => "Off",
                        None => "Unknown",
                    },
                    "isActive": channel.active,
                    "lastActivated": channel.last_activated,
                    "scheduledOffTime": channel.off_at.map(|at| {
                        (jiff::Timestamp::now() + at.saturating_duration_since(now)).to_string()
                    }),
                    "isOverridden": channel.overridden,
                })
            })
            .collect();
        json!({
            "boardId": board.board_id,
            "displayName": board.display_name,
            "boardType": board.board_type,
            "isConnected": state.connected,
            "state": match (enabled, state.connected, &state.error) {
                (false, ..) => "Disabled",
                (_, true, _) => "Connected",
                (_, _, Some(_)) => "Error",
                _ => "Disconnected",
            },
            "channelCount": board.channel_count,
            "pinsInOrder": board.pins_in_order,
            "usbPath": state.usb_path.as_ref().or(board.usb_path.as_ref()),
            "isPortBased": state.path_based,
            "errorMessage": state.error,
            "triggers": triggers,
            "currentRelayStates": state.confirmed.unwrap_or(0) & every_channel(board.channel_count),
            "startupBehavior": board.startup_behavior,
            "shutdownBehavior": board.shutdown_behavior,
            "serialNumber": state.serial,
            "gpio": board.gpio.as_ref().map(|gpio| json!({
                "lines": gpio.lines,
                "activeLow": gpio.active_low,
            })),
        })
    }

    /// The boards that are plugged in. A search asks unknown serial devices what they are.
    async fn list(self: &Arc<Self>, new: Option<BoardConfig>, search: bool) -> Result<Vec<Found>> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            // Questions to unknown serial devices must not mix with commands to a relay board.
            let _links = this.links.lock();
            let mut boards = this.saved.read(|config| config.boards.clone());
            boards.extend(new);
            this.hardware.list(&boards, search)
        })
        .await
        .map_err(|error| Error::internal(error.to_string()))?
        .map_err(Error::internal)
    }

    /// Every board that is plugged in, also the ones that are not set up. Without `search`, serial
    /// ones that are not set up are missing.
    pub async fn devices(self: &Arc<Self>, search: bool) -> Result<Value> {
        let found = self.list(None, search).await?;
        let state = self.state.lock();
        let count = |kind| found.iter().filter(|device| device.kind == kind).count();
        let devices: Vec<_> = found
            .iter()
            .map(|device| {
                json!({
                    "boardId": device.id,
                    "boardType": device.kind,
                    "serialNumber": device.serial,
                    "description": device.description,
                    "channelCount": device.channels,
                    "isInUse": state.boards.get(&device.id).is_some_and(|board| board.connected),
                    "usbPath": device.usb_path,
                    "isPathBased": device.path_based,
                    "channelCountDetected": device.channels_known,
                    "isAccessible": device.access_error.is_none(),
                    "accessError": device.access_error,
                })
            })
            .collect();
        Ok(json!({
            "devices": devices,
            "count": found.len(),
            "ftdiCount": count(BoardType::Ftdi),
            "hidCount": count(BoardType::UsbHid),
            "modbusCount": count(BoardType::Modbus),
        }))
    }
}

fn valid_count(kind: BoardType, count: u8) -> Result<()> {
    // LCUS boards say themselves how many they have, and there are some with 3 or 6.
    if !matches!(count, 1 | 2 | 4 | 8 | 16)
        && !(kind == BoardType::Lcus && (1..=8).contains(&count))
    {
        return Err(Error::bad_request(
            "Channel count must be one of: 1, 2, 4, 8, 16",
        ));
    }
    if matches!(kind, BoardType::Ftdi | BoardType::Lcus) && count > 8 {
        return Err(Error::bad_request(format!(
            "{} boards have at most 8 channels.",
            format!("{kind:?}").to_uppercase()
        )));
    }
    Ok(())
}

/// The same boards as the simulation of the C# version.
fn mock_boards() -> Vec<Found> {
    let board = |id: &str, kind, serial: Option<&str>, description: &str, channels, known| Found {
        id: id.into(),
        port_id: None,
        kind,
        serial: serial.map(String::from),
        description: description.into(),
        channels,
        channels_known: known,
        usb_path: id.strip_prefix("MODBUS:").map(String::from),
        path_based: serial.is_none(),
        access_error: None,
        plugged: "1".into(),
        port: Port::None,
        lasting: None,
    };
    let ftdi = "Mock 8-Channel FTDI Relay Board";
    vec![
        board("MOCK001", BoardType::Ftdi, Some("MOCK001"), ftdi, 8, false),
        board("MOCK002", BoardType::Ftdi, Some("MOCK002"), ftdi, 8, false),
        board(
            "HID:QAAMZ",
            BoardType::UsbHid,
            Some("QAAMZ"),
            "USBRelay4 - 4 Channel USB HID Relay",
            4,
            true,
        ),
        board(
            "HID:MOCK8",
            BoardType::UsbHid,
            Some("MOCK8"),
            "Generic 8-Channel USB HID Relay",
            8,
            true,
        ),
        board(
            "MODBUS:/dev/ttyUSB0",
            BoardType::Modbus,
            None,
            "Sainsmart 16-Channel Modbus Relay",
            16,
            false,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    pub(super) struct TestRelay {
        written: u16,
        writes: u32,
        fail_off: u32,
        mismatch: bool,
    }

    impl Driver for Arc<Mutex<TestRelay>> {
        fn set(
            &mut self,
            _: u8,
            wanted: u16,
            changed: u16,
        ) -> std::result::Result<Option<String>, String> {
            let mut relay = self.lock();
            relay.writes += 1;
            if wanted == 0 && relay.fail_off != 0 {
                relay.fail_off -= 1;
                return Err("test write failed".into());
            }
            if relay.mismatch {
                return Ok(Some("The relays may be wrong".into()));
            }
            relay.written = (relay.written & !changed) | (wanted & changed);
            Ok((relay.written != wanted).then(|| "The relays may be wrong".into()))
        }
    }

    fn players(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn delays(on: f64, off: u32) -> TriggerConfig {
        TriggerConfig {
            on_delay_seconds: on,
            off_delay_seconds: off,
            ..TriggerConfig::default()
        }
    }

    #[test]
    fn relay_follows_players() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let config = delays(2.0, 60);
        let mut relay = Channel::default();
        // Playback that ends before the on-delay never switches.
        relay.follow(players(&["a"]), &config, at(0));
        relay.follow(players(&[]), &config, at(1));
        relay.expire(at(10));
        assert!(!relay.on);
        relay.follow(players(&["a"]), &config, at(20));
        relay.expire(at(21));
        assert!(!relay.on);
        relay.expire(at(22));
        assert!(relay.on);
        // The second room keeps it on, and a new start cancels switching off.
        relay.follow(players(&["a", "b"]), &config, at(30));
        relay.follow(players(&["b"]), &config, at(40));
        relay.expire(at(200));
        assert!(relay.on);
        relay.follow(players(&[]), &config, at(200));
        relay.follow(players(&["a"]), &config, at(259));
        relay.expire(at(300));
        assert!(relay.on);
        relay.follow(players(&[]), &config, at(300));
        relay.expire(at(359));
        assert!(relay.on);
        relay.expire(at(360));
        assert!(!relay.on);
    }

    async fn with_board(name: &str) -> (std::path::PathBuf, Arc<Triggers>) {
        let dir = std::env::temp_dir().join(format!("mss-{name}-{}", config::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let triggers = Arc::new(Triggers::new(&dir, true));
        triggers.set_enabled(true).await.unwrap();
        triggers
            .add(
                Some("MOCK001".into()),
                None,
                BoardType::Ftdi,
                8,
                false,
                None,
            )
            .await
            .unwrap();
        (dir, triggers)
    }

    #[tokio::test]
    async fn the_board_limits_its_channels() {
        let (dir, triggers) = with_board("count").await;
        let mut board = mock_boards().remove(0);
        (board.id, board.serial, board.kind) = ("LCUS:1".into(), None, BoardType::Lcus);
        plug(&triggers, vec![board]);
        let add = |count| {
            triggers.add(
                Some("LCUS:1".into()),
                None,
                BoardType::Unknown,
                count,
                false,
                None,
            )
        };
        assert!(add(16).await.is_err());
        assert!(add(8).await.is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_some_boards_have_odd_channel_counts() {
        for count in 1..=8 {
            assert!(valid_count(BoardType::Lcus, count).is_ok(), "{count}");
        }
        for (kind, count) in [
            (BoardType::Lcus, 0),
            (BoardType::Lcus, 9),
            (BoardType::Ftdi, 5),
            (BoardType::Modbus, 3),
        ] {
            assert!(valid_count(kind, count).is_err(), "{kind:?} {count}");
        }
    }

    #[tokio::test]
    async fn the_wiring_of_an_ftdi_board_is_saved() {
        let (dir, triggers) = with_board("wiring").await;
        let saved = || {
            let board = Triggers::new(&dir, true).board("MOCK001").unwrap();
            (board.channel_count, board.driven_channels())
        };
        for (count, in_order, expected) in [
            (Some(4), Some(true), (4, 8)),
            (Some(2), None, (2, 8)),
            (Some(4), Some(false), (4, 4)),
        ] {
            let change = BoardChange {
                channel_count: count,
                pins_in_order: in_order,
                ..BoardChange::default()
            };
            triggers.change("MOCK001", change).await.unwrap();
            assert_eq!(saved(), expected);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn gpio_lines_tell_the_kind() {
        let (dir, triggers) = with_board("kind").await;
        let gpio = GpioSettings {
            lines: vec![17],
            active_low: Some(false),
        };
        let id = triggers
            .add(None, None, BoardType::Unknown, 8, false, Some(gpio))
            .await
            .unwrap();
        assert_eq!(triggers.board(&id).unwrap().board_type, BoardType::Gpio);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn gpio_boards_survive_a_restart() {
        let (dir, triggers) = with_board("gpio").await;
        let settings = |lines: &[i64]| GpioSettings {
            lines: lines.to_vec(),
            active_low: Some(true),
        };
        let add = |id: Option<&str>, gpio| {
            triggers.add(id.map(Into::into), None, BoardType::Gpio, 8, false, gpio)
        };
        assert!(add(None, None).await.is_err());
        assert!(add(None, Some(settings(&[17, 17]))).await.is_err());
        let id = add(None, Some(settings(&[22, 17, 27]))).await.unwrap();
        assert!(id.starts_with("GPIO:") && id.len() == 13, "{id}");
        assert!(add(Some("GPIO:other"), Some(settings(&[17])))
            .await
            .is_err());
        // The wiring decides how many channels there are.
        let change = BoardChange {
            channel_count: Some(16),
            ..BoardChange::default()
        };
        triggers.change(&id, change).await.unwrap();

        let again = Arc::new(Triggers::new(&dir, true));
        again.apply().await;
        again.hold(&id, 3, true).unwrap().await;
        assert!(again.hold(&id, 4, true).is_err());
        let status = again.board_status(&id, |sink| sink.into()).unwrap();
        assert_eq!(status["isConnected"], true);
        assert_eq!(status["channelCount"], 3);
        assert_eq!(status["currentRelayStates"], 4);
        assert_eq!(
            status["gpio"],
            json!({"lines": [22, 17, 27], "activeLow": true})
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn written(triggers: &Triggers) -> Option<u16> {
        triggers
            .links
            .lock()
            .get("MOCK001")
            .map(|link| link.written)
    }

    fn plug(triggers: &Triggers, boards: Vec<Found>) {
        let Hardware::Mock(present, _) = &triggers.hardware else {
            unreachable!()
        };
        *present.lock() = boards;
    }

    #[tokio::test]
    async fn a_board_that_returns_gets_its_relays_back() {
        let (_, triggers) = with_board("replug").await;
        triggers.hold("MOCK001", 3, true).unwrap().await;
        assert_eq!(written(&triggers), Some(0b100));

        plug(&triggers, Vec::new());
        assert!(triggers.apply().await.is_empty());
        assert_eq!(written(&triggers), None);
        assert!(triggers.test("MOCK001", 1, true).await.is_err());

        plug(&triggers, mock_boards());
        assert_eq!(triggers.apply().await.len(), 1);
        assert_eq!(written(&triggers), Some(0b100));

        // Plugged in again so quickly that nobody saw it missing.
        let mut boards = mock_boards();
        boards[0].plugged = "2".into();
        plug(&triggers, boards);
        triggers.apply().await;
        assert_eq!(triggers.links.lock()["MOCK001"].plugged, "2");
        assert_eq!(written(&triggers), Some(0b100));
    }

    #[tokio::test]
    async fn disabling_retries_the_all_off_write_before_saving() {
        let (dir, triggers) = with_board("disable-with-write-failure").await;
        let relay = faulty_relay(&triggers).await;
        relay.lock().fail_off = 1;

        triggers.set_enabled(false).await.unwrap();

        assert_eq!(relay.lock().written, 0);
        assert!(!Triggers::new(&dir, true)
            .saved
            .read(|config| config.enabled));
        assert_eq!(written(&triggers), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn mismatched_readback_is_unknown_and_retried_without_a_new_request() {
        let (dir, triggers) = with_board("readback-mismatch").await;
        let relay = faulty_relay(&triggers).await;
        relay.lock().mismatch = true;
        triggers.test("MOCK001", 1, false).await.unwrap_err();
        let status = triggers
            .board_status("MOCK001", |name| name.into())
            .unwrap();
        assert_eq!(status["isConnected"], true);
        assert_eq!(relay.lock().written, 1);
        assert_eq!(status["triggers"][0]["relayState"], "Unknown");
        assert!(status["errorMessage"].is_string());

        relay.lock().mismatch = false;
        triggers.apply_now(Instant::now() + INTERVAL);
        let status = triggers
            .board_status("MOCK001", |name| name.into())
            .unwrap();
        assert_eq!(relay.lock().written, 0);
        assert_eq!(status["triggers"][0]["relayState"], "Off");
        assert!(status["errorMessage"].is_null());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shrinking_a_board_retries_the_full_mask_until_dropped_relays_are_off() {
        let relay = Arc::new(Mutex::new(TestRelay::default()));
        let mut link = Link::open(
            &Port::Test(relay.clone()),
            "test",
            8,
            0b1000_0001,
            Instant::now(),
        )
        .ok()
        .unwrap();
        relay.lock().mismatch = true;
        let now = Instant::now();
        link.set(4, 1, now, false).unwrap();
        assert!(link.warning.is_some());
        assert_eq!(relay.lock().written, 0b1000_0001);

        // The next readback also needs to correct a retained relay that changed.
        relay.lock().mismatch = false;
        relay.lock().written = 0b1000_0000;
        link.set(4, 1, now + INTERVAL, false).unwrap();
        assert!(link.warning.is_none());
        assert_eq!(link.channel_count, 4);
        assert_eq!(relay.lock().written, 1);
    }

    #[tokio::test]
    async fn removing_a_board_with_failed_all_off_keeps_it_configured_for_retry() {
        let (dir, triggers) = with_board("remove-with-write-failure").await;
        let relay = faulty_relay(&triggers).await;
        relay.lock().fail_off = 2;

        assert!(triggers.remove("MOCK001").await.is_err());
        assert_eq!(relay.lock().written, 1);
        assert!(Triggers::new(&dir, true).board("MOCK001").is_ok());

        triggers.remove("MOCK001").await.unwrap();

        assert_eq!(relay.lock().written, 0);
        assert!(Triggers::new(&dir, true).board("MOCK001").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_board_that_never_opened_can_be_removed() {
        let (dir, triggers) = with_board("remove-never-opened").await;
        let mut boards = mock_boards();
        boards[0].plugged = "other".into();
        boards[0].port = Port::Serial("/dev/does-not-exist".into(), BoardType::Modbus);
        plug(&triggers, boards);
        triggers.hold("MOCK001", 1, true).unwrap().await;
        triggers.remove("MOCK001").await.unwrap();
        assert!(Triggers::new(&dir, true).board("MOCK001").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn an_unplugged_board_can_be_removed_while_its_relay_was_on() {
        let (dir, triggers) = with_board("remove-unplugged").await;
        faulty_relay(&triggers).await;
        plug(&triggers, Vec::new());
        triggers.apply().await;
        triggers.remove("MOCK001").await.unwrap();
        assert!(Triggers::new(&dir, true).board("MOCK001").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_board_that_reads_back_wrongly_can_be_disabled_and_removed() {
        let (dir, triggers) = with_board("remove-mismatch").await;
        let relay = faulty_relay(&triggers).await;
        relay.lock().mismatch = true;
        let before = relay.lock().writes;
        triggers.set_enabled(false).await.unwrap();
        assert_eq!(
            relay.lock().writes,
            before + 2,
            "tried again with a new link"
        );
        triggers.set_enabled(true).await.unwrap();
        triggers.remove("MOCK001").await.unwrap();
        assert!(Triggers::new(&dir, true).board("MOCK001").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_relay_that_reads_back_wrongly_is_retried_less_and_less_often() {
        let (dir, triggers) = with_board("retry-pause").await;
        let relay = faulty_relay(&triggers).await;
        relay.lock().mismatch = true;
        let start = Instant::now();
        triggers
            .state
            .lock()
            .boards
            .get_mut("MOCK001")
            .unwrap()
            .channels[0]
            .on = false;
        let writes_until = |seconds: u64| {
            triggers.apply_now(start + Duration::from_secs(seconds));
            relay.lock().writes
        };
        let first = writes_until(0);
        let later = [1, 2, 4, 6, 10, 14].map(|seconds| writes_until(seconds) - first);
        assert_eq!(later, [0, 1, 1, 2, 2, 3]);
        // A new request and the end of the program do not wait.
        triggers
            .state
            .lock()
            .boards
            .get_mut("MOCK001")
            .unwrap()
            .channels[1]
            .on = true;
        assert_eq!(writes_until(15) - first, 4);
        triggers.state.lock().closing = true;
        assert_eq!(writes_until(15) - first, 5);
        std::fs::remove_dir_all(dir).unwrap();
    }

    async fn faulty_relay(triggers: &Arc<Triggers>) -> Arc<Mutex<TestRelay>> {
        let relay = Arc::new(Mutex::new(TestRelay::default()));
        let mut boards = mock_boards();
        boards[0].plugged = "test".into();
        boards[0].port = Port::Test(relay.clone());
        plug(triggers, boards);
        triggers.hold("MOCK001", 1, true).unwrap().await;
        assert_eq!(relay.lock().written, 1);
        relay
    }

    #[tokio::test]
    async fn a_relay_that_a_file_lists_twice_can_be_changed() {
        let (dir, triggers) = with_board("twice").await;
        let twice = |config: &mut Saved| {
            for off_delay_seconds in [11, 22] {
                config.boards[0].triggers.push(TriggerConfig {
                    channel: 1,
                    off_delay_seconds,
                    ..TriggerConfig::default()
                });
            }
        };
        triggers.saved.update(twice).unwrap();
        let change = |trigger: &mut TriggerConfig| trigger.on_delay_seconds = 5.0;
        triggers.configure("MOCK001", 1, change).await.unwrap();
        let saved = triggers
            .saved
            .read(|config| config.boards[0].triggers.clone());
        assert_eq!(saved.len(), 1);
        // The first one is the one that counts everywhere else.
        assert_eq!(
            (saved[0].off_delay_seconds, saved[0].on_delay_seconds),
            (11, 5.0)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn override_and_shutdown() {
        let (dir, triggers) = with_board("override").await;
        let dac = |trigger: &mut TriggerConfig| trigger.custom_sink_names = vec!["dac".into()];
        triggers.configure("MOCK001", 1, dac).await.unwrap();
        let at_once = |trigger: &mut TriggerConfig| trigger.off_delay_seconds = 0;
        triggers.configure("MOCK001", 1, at_once).await.unwrap();
        let play = |names: &[&str]| {
            names
                .iter()
                .map(|n| (n.to_string(), "dac".into()))
                .collect()
        };
        triggers.sync(play(&["a"]));
        triggers.apply().await;
        assert_eq!(written(&triggers), Some(1));
        // Held on: the end of playback does not matter until it is released.
        triggers.hold("MOCK001", 1, true).unwrap().await;
        triggers.sync(play(&[]));
        triggers.apply().await;
        assert_eq!(written(&triggers), Some(1));
        triggers.hold("MOCK001", 1, false).unwrap().await;
        assert_eq!(written(&triggers), Some(0));

        triggers.test("MOCK001", 8, true).await.unwrap();
        triggers.shutdown().await;
        assert_eq!(written(&triggers), Some(0));
        triggers.sync(play(&["a"]));
        triggers.apply().await;
        assert_eq!(written(&triggers), Some(0));

        // "All ON" survives a restart of the program.
        let change = BoardChange {
            startup_behavior: Some(Behavior::AllOn),
            shutdown_behavior: Some(Behavior::NoChange),
            channel_count: Some(4),
            ..BoardChange::default()
        };
        triggers.change("MOCK001", change).await.unwrap();
        let again = Arc::new(Triggers::new(&dir, true));
        again.apply().await;
        assert_eq!(written(&again), Some(0b1111));
        again.shutdown().await;
        assert_eq!(written(&again), Some(0b1111));
        again.set_enabled(false).await.unwrap();
        assert_eq!(written(&again), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
