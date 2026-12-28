//! Relay boards behind a CH340 serial chip. Two kinds exist: Modbus with 16 relays and LCUS with
//! up to eight. The chip is in many other devices, too, so nothing is sent without being asked.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::fs::{fcntl_setfl, makedev, mknodat, FileType, Mode, OFlags, CWD};
use rustix::termios::{
    self, ControlModes, OptionalActions, QueueSelector, SpecialCodeIndex, Termios,
};

use super::{every_channel, Driver, Found, Port};
use crate::config::{BoardConfig, BoardType};

/// The CH340 as sysfs names it.
const VENDOR: &str = "1a86";
const PRODUCT: &str = "7523";
/// Every Modbus board listens to this address.
const ADDRESS: u8 = 0xfe;
const READ_COILS: u8 = 0x01;
const WRITE_COIL: u8 = 0x05;
const WRITE_COILS: u8 = 0x0f;
/// An LCUS board answers this with one byte per relay.
const LCUS_STATUS: u8 = 0xff;
/// An LCUS board needs this long for a command. It does not say when it is done.
const PAUSE: Duration = Duration::from_millis(100);

/// A serial port with a CH340 chip.
#[derive(Debug, PartialEq)]
struct Serial {
    /// Such as `ttyUSB0`, which changes with the order of plugging.
    name: String,
    /// Such as `1-3.2`.
    usb_port: String,
    plugged: String,
}

/// Boards that are set up are recognized by their id. Others are only found with `search`, because
/// that sends something to every device with this chip.
pub fn find(boards: &[BoardConfig], search: bool) -> Vec<Found> {
    find_in(Path::new("/sys/class/tty"), boards, search)
}

fn find_in(class: &Path, boards: &[BoardConfig], search: bool) -> Vec<Found> {
    let mut found = Vec::new();
    for serial in ports(class) {
        let file = PathBuf::from("/dev").join(&serial.name);
        let configured = |id: &dyn Fn(BoardType) -> String| {
            let mut kinds = [BoardType::Modbus, BoardType::Lcus].into_iter();
            kinds.find_map(|kind| {
                let board = boards.iter().find(|board| board.board_id == id(kind))?;
                Some((kind, board.channel_count))
            })
        };
        // The USB port says which board it is. The name can belong to another one by now.
        let by_port = configured(&|kind| hash_id(kind, &serial.usb_port));
        let named = by_port.is_none();
        let known = by_port.or_else(|| configured(&|kind| name_id(kind, &file)));
        let (kind, channels) = match known {
            Some(known) => known,
            None if !search => continue,
            None => match probe(&file) {
                Ok(Some(board)) => board,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!("Search for relay boards: {error}");
                    continue;
                }
            },
        };
        found.push(Found {
            id: hash_id(kind, &serial.usb_port),
            port_id: named.then(|| name_id(kind, &file)),
            kind,
            serial: None,
            description: format!("{kind:?} Relay Board ({channels}ch, {})", serial.name),
            channels,
            channels_known: kind == BoardType::Lcus,
            path_based: true,
            access_error: None,
            plugged: serial.plugged,
            usb_path: Some(serial.usb_port.clone()),
            port: Port::Serial(file, kind),
            lasting: Some(hash_id(kind, &serial.usb_port)),
        });
    }
    found
}

/// Docker does not show serial ports that are plugged in later. `device` is their folder in sysfs.
fn make_node(device: &Path, file: &Path) {
    let make = || {
        let numbers = std::fs::read_to_string(device.join("dev")).ok()?;
        let (major, minor) = numbers.trim().split_once(':')?;
        let numbers = makedev(major.parse().ok()?, minor.parse().ok()?);
        let mode = Mode::RUSR | Mode::WUSR;
        // Without the right to do this, opening the port reports the problem.
        mknodat(CWD, file, FileType::CharacterDevice, mode, numbers).ok()
    };
    if !file.exists() {
        make();
    }
}

fn ports(class: &Path) -> Vec<Serial> {
    let port = |entry: std::fs::DirEntry| {
        let name = entry.file_name().into_string().ok()?;
        if !name.starts_with("ttyUSB") {
            return None;
        }
        let device = entry.path().join("device").canonicalize().ok()?;
        let usb_port = usb_port(device.to_str()?)?.to_owned();
        let usb = device.parent()?.parent()?;
        let read = |file: &str| {
            Some(
                std::fs::read_to_string(usb.join(file))
                    .ok()?
                    .trim()
                    .to_owned(),
            )
        };
        if read("idVendor")? != VENDOR || read("idProduct")? != PRODUCT {
            return None;
        }
        let plugged = format!("{usb_port}/{}", read("devnum")?);
        Some(Serial {
            name,
            usb_port,
            plugged,
        })
    };
    let entries = std::fs::read_dir(class).into_iter().flatten().flatten();
    let mut ports: Vec<_> = entries.filter_map(port).collect();
    ports.sort_by(|a, b| a.name.cmp(&b.name));
    ports
}

/// Names the USB port. `device` is the real path of the serial port below /sys.
fn usb_port(device: &str) -> Option<&str> {
    let interface = device.rsplit('/').nth(1)?;
    Some(interface.split_once(':')?.0)
}

fn prefix(kind: BoardType) -> String {
    format!("{kind:?}").to_uppercase()
}

fn hash_id(kind: BoardType, usb_port: &str) -> String {
    let hash = format!("{:X}", md5::compute(usb_port));
    format!("{}:{}", prefix(kind), &hash[..8])
}

/// The id in files of the C# version, which wants the hash but does not find the USB port.
fn name_id(kind: BoardType, file: &Path) -> String {
    format!("{}:{}", prefix(kind), file.display())
}

/// Modbus ASCII: hexadecimal text whose bytes add up to zero.
fn modbus(function: u8, data: &[u8]) -> String {
    let mut bytes = vec![ADDRESS, function];
    bytes.extend(data);
    let sum = bytes.iter().fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
    bytes.push(sum.wrapping_neg());
    let hex: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
    format!(":{hex}\r\n")
}

fn lcus(channel: u8, on: bool) -> [u8; 4] {
    let on = u8::from(on);
    [
        0xa0,
        channel,
        on,
        0xa0_u8.wrapping_add(channel).wrapping_add(on),
    ]
}

/// The relays in the answer to `READ_COILS`.
fn coils(answer: &[u8]) -> Option<u16> {
    let hex = std::str::from_utf8(answer).ok()?.trim_end();
    let bytes = u64::from_str_radix(hex.strip_prefix(':').filter(|hex| hex.len() == 12)?, 16);
    let bytes = bytes.ok()?.to_be_bytes();
    let sum = bytes.iter().fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
    let [_, _, ADDRESS, READ_COILS, 2, low, high, _] = bytes else {
        return None;
    };
    (sum == 0).then_some(u16::from_le_bytes([low, high]))
}

/// One byte per relay in the answer to `LCUS_STATUS`.
fn states(answer: &[u8]) -> Option<&[u8]> {
    let valid = (1..=8).contains(&answer.len()) && answer.iter().all(|state| *state <= 1);
    valid.then_some(answer)
}

/// Finds out what is connected: the kind of board and its number of relays.
fn probe(file: &Path) -> Result<Option<(BoardType, u8)>, String> {
    let mut line = Line::open(file)?;
    if line.is_modbus()? {
        return Ok(Some((BoardType::Modbus, 16)));
    }
    std::thread::sleep(PAUSE);
    Ok(line.lcus_channels()?.map(|count| (BoardType::Lcus, count)))
}

/// An open serial port with 9600 baud, 8 bits, no parity, and the settings it had before.
struct Line(File, Termios);

impl Drop for Line {
    /// The port may belong to something else that only got asked.
    fn drop(&mut self) {
        let _ = termios::tcsetattr(&self.0, OptionalActions::Now, &self.1);
        let _ = termios::ioctl_tiocnxcl(&self.0);
    }
}

impl Line {
    fn open(file: &Path) -> Result<Self, String> {
        if let Some(name) = file.file_name() {
            make_node(&Path::new("/sys/class/tty").join(name), file);
        }
        let open = || -> std::io::Result<Self> {
            let port = File::options()
                .read(true)
                .write(true)
                // Without NONBLOCK it would wait for a modem.
                .custom_flags((OFlags::NOCTTY | OFlags::NONBLOCK).bits() as i32)
                .open(file)?;
            let before = termios::tcgetattr(&port)?;
            termios::ioctl_tiocexcl(&port)?;
            let port = Self(port, before.clone());
            let mut mode = before;
            mode.make_raw();
            mode.control_modes |= ControlModes::CREAD | ControlModes::CLOCAL;
            mode.control_modes -= ControlModes::CSTOPB | ControlModes::CRTSCTS;
            mode.set_speed(9600)?;
            // A read ends when nothing comes for 0.2 s.
            mode.special_codes[SpecialCodeIndex::VMIN] = 0;
            mode.special_codes[SpecialCodeIndex::VTIME] = 2;
            termios::tcsetattr(&port.0, OptionalActions::Now, &mode)?;
            fcntl_setfl(&port.0, OFlags::empty())?;
            Ok(port)
        };
        open().map_err(|error| format!("{} cannot be opened: {error}", file.display()))
    }

    /// Sends a command and returns the answer up to `end` or until nothing more comes.
    fn ask(&mut self, command: &[u8], end: Option<u8>) -> Result<Vec<u8>, String> {
        let mut ask = || -> std::io::Result<Vec<u8>> {
            termios::tcflush(&self.0, QueueSelector::IOFlush)?;
            self.0.write_all(command)?;
            let mut answer = Vec::new();
            let mut buffer = [0; 64];
            // Nothing useful is longer, and a device that never stops must not hold up the relays.
            while answer.len() < 128 && end.is_none_or(|end| answer.last() != Some(&end)) {
                match self.0.read(&mut buffer)? {
                    0 => break,
                    count => answer.extend(&buffer[..count]),
                }
            }
            Ok(answer)
        };
        ask().map_err(|error| format!("The relay board is gone: {error}"))
    }

    fn modbus(&mut self, function: u8, data: &[u8]) -> Result<Vec<u8>, String> {
        self.ask(modbus(function, data).as_bytes(), Some(b'\n'))
    }

    fn is_modbus(&mut self) -> Result<bool, String> {
        Ok(self.modbus(READ_COILS, &[0, 0, 0, 16])?.starts_with(b":"))
    }

    fn lcus_channels(&mut self) -> Result<Option<u8>, String> {
        let answer = self.ask(&[LCUS_STATUS], None)?;
        Ok(states(&answer).map(|states| states.len() as u8))
    }

    /// Compares the relays with what they should be and returns a warning if they differ.
    fn check(&mut self, kind: BoardType, used: u16, wanted: u16) -> Result<Option<String>, String> {
        let mut warning = None;
        for attempt in 0..3 {
            if attempt > 0 {
                std::thread::sleep(PAUSE);
            }
            let answer = match kind {
                BoardType::Lcus => self.ask(&[LCUS_STATUS], None)?,
                _ => self.modbus(READ_COILS, &[0, 0, 0, 16])?,
            };
            let actual = match kind {
                BoardType::Lcus => states(&answer).map(|states| {
                    let bits = states.iter().zip(0..).map(|(on, at)| u16::from(*on) << at);
                    bits.sum()
                }),
                _ => coils(&answer),
            };
            match actual {
                Some(actual) if (actual ^ wanted) & used == 0 => return Ok(None),
                Some(actual) => {
                    warning = Some(format!(
                        "The relays may be wrong: {actual:#b} instead of {wanted:#b}"
                    ));
                }
                None if answer.is_empty() && warning.is_none() => {
                    warning = Some("The relay board does not confirm the commands.".into());
                }
                // An unrelated reply has no information about the relay state.
                None => {}
            }
        }
        Ok(warning)
    }
}

pub struct Link {
    line: Line,
    kind: BoardType,
}

impl Link {
    pub fn open(file: &Path, kind: BoardType) -> Result<Self, String> {
        let mut line = Line::open(file)?;
        let answers = match kind {
            BoardType::Lcus => line.lcus_channels()?.is_some(),
            _ => line.is_modbus()?,
        };
        if !answers {
            return Err(format!(
                "No {kind:?} relay board answers at {}.",
                file.display()
            ));
        }
        Ok(Self { line, kind })
    }
}

impl Driver for Link {
    fn set(
        &mut self,
        channel_count: u8,
        wanted: u16,
        changed: u16,
    ) -> Result<Option<String>, String> {
        let all = changed == every_channel(channel_count);
        if self.kind == BoardType::Modbus && all {
            let bytes = channel_count.div_ceil(8);
            let mut data = vec![0, 0, 0, channel_count, bytes];
            data.extend(&wanted.to_le_bytes()[..usize::from(bytes)]);
            self.line.modbus(WRITE_COILS, &data)?;
        } else {
            for channel in (0..channel_count).filter(|channel| changed & (1 << channel) != 0) {
                let on = wanted & (1 << channel) != 0;
                if self.kind == BoardType::Modbus {
                    let value = if on { 0xff } else { 0 };
                    self.line.modbus(WRITE_COIL, &[0, channel, value, 0])?;
                } else {
                    let sent = self.line.0.write_all(&lcus(channel + 1, on));
                    sent.map_err(|error| format!("The relay board is gone: {error}"))?;
                    std::thread::sleep(PAUSE);
                }
            }
        }
        self.line
            .check(self.kind, every_channel(channel_count), wanted)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use parking_lot::Mutex;
    use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};

    use super::*;
    use crate::triggers::{self, Hardware, Triggers};

    /// The frames of the C# tests, which took them from the manuals.
    #[test]
    fn frames() {
        assert_eq!(modbus(0x01, &[0, 0, 0, 16]), ":FE0100000010F1\r\n");
        assert_eq!(modbus(0x05, &[0, 0, 0xff, 0]), ":FE050000FF00FE\r\n");
        assert_eq!(modbus(0x05, &[0, 0, 0, 0]), ":FE0500000000FD\r\n");
        assert_eq!(modbus(0x05, &[0, 15, 0xff, 0]), ":FE05000FFF00EF\r\n");
        assert_eq!(lcus(1, true), [0xa0, 1, 1, 0xa2]);
        assert_eq!(lcus(1, false), [0xa0, 1, 0, 0xa1]);
        assert_eq!(lcus(8, true), [0xa0, 8, 1, 0xa9]);
    }

    #[test]
    fn ids_name_the_usb_port() {
        let direct = "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-3/1-3:1.0/ttyUSB0";
        assert_eq!(usb_port(direct), Some("1-3"));
        // Two boards on one hub must not get the same id.
        let hub = "/sys/devices/platform/xhci/usb1/1-3/1-3.2/1-3.2:1.0/ttyUSB1";
        assert_eq!(usb_port(hub), Some("1-3.2"));
        assert_eq!(usb_port("/sys/devices/platform/serial8250/tty/ttyS0"), None);
        // printf 1-3.2 | md5sum
        assert_eq!(hash_id(BoardType::Modbus, "1-3.2"), "MODBUS:C4A8FC00");
    }

    #[test]
    fn lists_only_ports_with_this_chip() {
        let root = std::env::temp_dir().join(format!("mss-serial-{}", crate::config::new_id()));
        let class = root.join("class");
        std::fs::create_dir_all(&class).unwrap();
        for (name, port, vendor) in [
            ("ttyUSB0", "1-3", "10c4"),
            ("ttyUSB1", "1-4.1", "1a86"),
            ("ttyUSB2", "2-1", "1a86"),
        ] {
            let usb = root.join("usb1").join(port);
            let device = usb.join(format!("{port}:1.0")).join(name);
            std::fs::create_dir_all(&device).unwrap();
            std::fs::write(usb.join("idVendor"), format!("{vendor}\n")).unwrap();
            std::fs::write(usb.join("idProduct"), "7523\n").unwrap();
            std::fs::write(usb.join("devnum"), "12\n").unwrap();
            std::fs::create_dir(class.join(name)).unwrap();
            std::os::unix::fs::symlink(&device, class.join(name).join("device")).unwrap();
        }
        std::fs::create_dir(class.join("tty0")).unwrap();
        let port = |name: &str, usb_port: &str| Serial {
            name: name.into(),
            usb_port: usb_port.into(),
            plugged: format!("{usb_port}/12"),
        };
        assert_eq!(
            ports(&class),
            [port("ttyUSB1", "1-4.1"), port("ttyUSB2", "2-1")]
        );

        // Boards that are set up are found without asking them, also under the ids of the C# version.
        let board = |id: &str, kind, channel_count| BoardConfig {
            board_id: id.into(),
            board_type: kind,
            channel_count,
            ..BoardConfig::default()
        };
        let boards = [
            board("LCUS:/dev/ttyUSB1", BoardType::Lcus, 4),
            board(&hash_id(BoardType::Modbus, "2-1"), BoardType::Modbus, 16),
        ];
        let found = find_in(&class, &boards, false);
        let found: Vec<_> = found
            .iter()
            .map(|found| (found.kind, found.channels, found.port_id.as_deref()))
            .collect();
        assert_eq!(
            found,
            [
                (BoardType::Lcus, 4, Some("LCUS:/dev/ttyUSB1")),
                (BoardType::Modbus, 16, None),
            ]
        );
        assert!(find_in(&class, &[], false).is_empty());

        // After a restart a board can have the port name that is saved for another one.
        for stale in [BoardType::Lcus, BoardType::Modbus] {
            let boards = [
                board(&name_id(stale, Path::new("/dev/ttyUSB1")), stale, 8),
                board(&hash_id(BoardType::Lcus, "1-4.1"), BoardType::Lcus, 4),
            ];
            let hardware = Hardware::Mock(Mutex::new(find_in(&class, &boards, false)), 0.into());
            let found = hardware.list(&boards, false).unwrap();
            let found: Vec<_> = found.iter().map(|f| (f.id.as_str(), f.channels)).collect();
            assert_eq!(found, [(boards[1].board_id.as_str(), 4)], "{stale:?}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    type Relays = Arc<Mutex<(u16, Vec<Vec<u8>>)>>;

    /// A pseudo terminal with a board behind it. `answer` gets every message and the relays.
    fn board(answer: impl Fn(&[u8], &mut u16) -> Vec<u8> + Send + 'static) -> (PathBuf, Relays) {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let path = PathBuf::from(ptsname(&master, Vec::new()).unwrap().into_string().unwrap());
        let relays = Relays::default();
        let state = relays.clone();
        std::thread::spawn(move || {
            let mut port = File::from(master);
            let mut buffer = [0; 256];
            loop {
                match port.read(&mut buffer) {
                    Ok(count) => {
                        let mut state = state.lock();
                        state.1.push(buffer[..count].to_vec());
                        let reply = answer(&buffer[..count], &mut state.0);
                        port.write_all(&reply).unwrap();
                    }
                    // Nobody has the other side open.
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
                }
            }
        });
        (path, relays)
    }

    #[test]
    fn unexpected_replies_do_not_warn_or_clear_a_readback_mismatch() {
        for mismatch_first in [false, true] {
            let (path, _) = board(move |_, requests| {
                *requests += 1;
                if mismatch_first && *requests == 1 {
                    modbus(READ_COILS, &[2, 1, 0]).into_bytes()
                } else {
                    b"unexpected\r\n".to_vec()
                }
            });
            let warning = Line::open(&path)
                .unwrap()
                .check(BoardType::Modbus, 0xff, 0)
                .unwrap();
            assert_eq!(warning.is_some(), mismatch_first);
            if let Some(warning) = warning {
                assert!(warning.contains("may be wrong"), "{warning}");
            }
        }
    }

    fn modbus_board() -> (PathBuf, Relays) {
        modbus_board_with(0)
    }

    /// `stuck` relays are always on.
    fn modbus_board_with(stuck: u16) -> (PathBuf, Relays) {
        board(move |message, relays| {
            let text = std::str::from_utf8(message).unwrap_or_default();
            // Like a real board it says nothing to what it does not understand.
            let Some(hex) = text.strip_prefix(':').and_then(|t| t.strip_suffix("\r\n")) else {
                return Vec::new();
            };
            let bytes: Vec<_> = (0..hex.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
                .collect();
            assert_eq!(bytes.iter().fold(0_u8, |sum, b| sum.wrapping_add(*b)), 0);
            assert_eq!(bytes[0], 0xfe);
            match bytes[1] {
                0x01 => {
                    let [low, high] = (*relays | stuck).to_le_bytes();
                    return modbus(READ_COILS, &[2, low, high]).into_bytes();
                }
                0x05 => {
                    let bit = 1 << u16::from_be_bytes([bytes[2], bytes[3]]);
                    *relays = if bytes[4] == 0xff {
                        *relays | bit
                    } else {
                        *relays & !bit
                    };
                }
                0x0f => {
                    let count = u16::from_be_bytes([bytes[4], bytes[5]]);
                    assert_eq!(bytes[6], count.div_ceil(8) as u8);
                    assert_eq!(bytes.len(), 8 + usize::from(bytes[6]));
                    let wanted = bytes[7..bytes.len() - 1]
                        .iter()
                        .enumerate()
                        .fold(0, |bits, (at, byte)| bits | u16::from(*byte) << (8 * at));
                    // Relays that the command does not name stay as they are.
                    let named = every_channel(count as u8);
                    *relays = *relays & !named | wanted & named;
                }
                other => panic!("function {other}"),
            }
            message.to_vec()
        })
    }

    fn lcus_board() -> (PathBuf, Relays) {
        lcus_board_with(4, 0)
    }

    fn lcus_board_with(count: u8, stuck: u16) -> (PathBuf, Relays) {
        board(move |message, relays| {
            if message == [0xff] {
                return (0..count)
                    .map(|channel| ((*relays | stuck) >> channel) as u8 & 1)
                    .collect();
            }
            for frame in message.chunks(4).filter(|frame| frame[0] == 0xa0) {
                assert_eq!(
                    frame[3],
                    frame[0].wrapping_add(frame[1]).wrapping_add(frame[2])
                );
                let bit = 1 << (frame[1] - 1);
                *relays = if frame[2] == 1 {
                    *relays | bit
                } else {
                    *relays & !bit
                };
            }
            Vec::new()
        })
    }

    #[test]
    fn tells_the_boards_apart() {
        assert_eq!(probe(&modbus_board().0), Ok(Some((BoardType::Modbus, 16))));
        assert_eq!(probe(&lcus_board().0), Ok(Some((BoardType::Lcus, 4))));
        assert_eq!(probe(&board(|_, _| Vec::new()).0), Ok(None));
        assert_eq!(probe(&board(|_, _| b"ok\r\n".to_vec()).0), Ok(None));
        assert!(probe(Path::new("/dev/ttyUSB99")).is_err());
    }

    fn wait(relays: &Relays, wanted: u16) {
        for _ in 0..200 {
            if relays.lock().0 == wanted {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("relays are {:#b} instead of {wanted:#b}", relays.lock().0);
    }

    #[test]
    fn switches_modbus() {
        let (path, relays) = modbus_board();
        relays.lock().0 = 0xffff;
        let mut link = Link::open(&path, BoardType::Modbus).unwrap();
        relays.lock().1.clear();
        link.set(16, 0x8001, 0xffff).unwrap();
        wait(&relays, 0x8001);
        let commands = || {
            let all = &relays.lock().1;
            let question = modbus(READ_COILS, &[0, 0, 0, 16]).into_bytes();
            all.iter().filter(|message| **message != question).count()
        };
        assert_eq!(commands(), 1, "one command for all relays");
        link.set(16, 0x8100, 0x0101).unwrap();
        wait(&relays, 0x8100);
        assert_eq!(commands(), 3, "one command per changed relay");
        link.set(8, 0b11, 0xff).unwrap();
        wait(&relays, 0x8103);
    }

    #[test]
    fn switches_lcus() {
        let (path, relays) = lcus_board();
        relays.lock().0 = 0b1111;
        let mut link = Link::open(&path, BoardType::Lcus).unwrap();
        link.set(4, 0b0101, 0b1111).unwrap();
        wait(&relays, 0b0101);
        relays.lock().1.clear();
        link.set(4, 0b0111, 0b0010).unwrap();
        wait(&relays, 0b0111);
        let sent = relays.lock().1.concat();
        assert_eq!(sent, [&lcus(2, true)[..], &[LCUS_STATUS]].concat());
    }

    #[test]
    fn a_relay_that_did_not_switch_is_reported() {
        for (kind, (path, _)) in [
            (BoardType::Modbus, modbus_board_with(0b100)),
            (BoardType::Lcus, lcus_board_with(4, 0b100)),
        ] {
            let mut link = Link::open(&path, kind).unwrap();
            assert_eq!(link.set(4, 0b111, 0b1111), Ok(None), "{kind:?}");
            let warning = link.set(4, 0b001, 0b110).unwrap().unwrap();
            assert!(warning.contains("may be wrong"), "{warning}");
            // A channel without a relay does not matter.
            assert_eq!(link.set(2, 0b001, 0b11), Ok(None), "{kind:?}");
        }
    }

    #[test]
    fn a_board_that_stops_answering_is_reported() {
        let once = std::sync::atomic::AtomicBool::new(true);
        let (path, _) = board(move |_, _| {
            let first = once.swap(false, Ordering::Relaxed);
            if first {
                b":FE01020000FF\r\n".to_vec()
            } else {
                Vec::new()
            }
        });
        let mut link = Link::open(&path, BoardType::Modbus).unwrap();
        // It stays open. Opening it again and again would switch every relay each time.
        let warning = link.set(16, 1, 1).unwrap().unwrap();
        assert!(warning.contains("does not confirm"), "{warning}");
    }

    #[tokio::test]
    async fn many_boards_go_off_in_time() {
        let boards: Vec<_> = (0..4).map(|_| lcus_board_with(8, 0)).collect();
        let (dir, triggers) = with_port(&boards[0].0, BoardType::Lcus).await;
        {
            let Hardware::Mock(present, _) = &triggers.hardware else {
                unreachable!()
            };
            let mut present = present.lock();
            let first = present.remove(0);
            for (number, (path, _)) in boards.iter().enumerate() {
                present.push(Found {
                    id: format!("LCUS:{number}"),
                    port_id: None,
                    port: Port::Serial(path.clone(), BoardType::Lcus),
                    lasting: None,
                    ..first.clone()
                });
            }
        }
        let update = |config: &mut triggers::Saved| {
            for number in 0..4 {
                config.boards.push(BoardConfig {
                    board_id: format!("LCUS:{number}"),
                    board_type: BoardType::Lcus,
                    channel_count: 8,
                    startup_behavior: triggers::Behavior::AllOn,
                    ..BoardConfig::default()
                });
            }
        };
        triggers.saved.update(update).unwrap();
        triggers.start_boards();
        triggers.apply().await;
        for (_, relays) in &boards {
            wait(relays, 0xff);
        }
        let start = std::time::Instant::now();
        triggers.shutdown().await;
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );
        for (_, relays) in &boards {
            assert_eq!(relays.lock().0, 0);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Docker does not show serial ports that are plugged in later.
    #[test]
    fn a_missing_port_file_is_created() {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let dir = std::env::temp_dir().join(format!("mss-node-{}", crate::config::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("dev"), "188:7\n").unwrap();
        let file = dir.join("ttyUSB7");
        make_node(&dir, &file);
        let node = std::fs::metadata(&file).unwrap();
        assert!(node.file_type().is_char_device());
        assert_eq!(node.rdev(), rustix::fs::makedev(188, 7));
        make_node(&dir, &file);
        make_node(&dir.join("gone"), &dir.join("ttyUSB8"));
        assert!(!dir.join("ttyUSB8").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn channels_that_are_dropped_go_off() {
        for (kind, (path, relays), count) in [
            (BoardType::Modbus, modbus_board(), 16),
            (BoardType::Lcus, lcus_board(), 4),
        ] {
            let last = 1 << (count - 1);
            let port = Port::Serial(path, kind);
            let now = tokio::time::Instant::now();
            let open = triggers::Link::open(&port, "1", count, last | 0b01, now);
            let mut link = open.ok().unwrap();
            wait(&relays, last | 0b01);
            link.set(2, 0b10, now, false).unwrap();
            wait(&relays, 0b10);
        }
    }

    #[test]
    fn a_search_leaves_the_port_as_it_was() {
        let (path, _) = board(|_, _| Vec::new());
        // Somebody else uses it already.
        let other = File::options().read(true).write(true).open(&path).unwrap();
        let mode = || {
            let mode = termios::tcgetattr(&other).unwrap();
            (mode.output_speed(), mode.local_modes, mode.input_modes)
        };
        let before = mode();
        assert_ne!(before.0, 9600);
        assert_eq!(probe(&path), Ok(None));
        assert_eq!(mode(), before);
        assert!(File::open(&path).is_ok(), "no longer reserved");
    }

    /// Simulated hardware with one real serial port.
    async fn with_port(path: &Path, kind: BoardType) -> (PathBuf, Arc<Triggers>) {
        let dir = std::env::temp_dir().join(format!("mss-port-{}", crate::config::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let triggers = Arc::new(Triggers::new(&dir, true));
        triggers.set_enabled(true).await.unwrap();
        plug(&triggers, path, kind, "1");
        (dir, triggers)
    }

    fn plug(triggers: &Triggers, path: &Path, kind: BoardType, plugged: &str) {
        let Hardware::Mock(present, _) = &triggers.hardware else {
            unreachable!()
        };
        *present.lock() = vec![Found {
            id: hash_id(kind, "1-3"),
            port_id: Some(name_id(kind, Path::new("/dev/ttyUSB0"))),
            kind,
            serial: None,
            description: String::new(),
            channels: 4,
            channels_known: true,
            path_based: true,
            access_error: None,
            plugged: plugged.into(),
            usb_path: Some("1-3".into()),
            port: Port::Serial(path.into(), kind),
            lasting: Some(hash_id(kind, "1-3")),
        }];
    }

    /// Settings of the C# version with a board that has the name of its serial port.
    fn old_board(triggers: &Triggers) {
        let update = |config: &mut triggers::Saved| {
            config.boards.push(BoardConfig {
                board_id: "LCUS:/dev/ttyUSB0".into(),
                display_name: Some("Rack".into()),
                board_type: BoardType::Lcus,
                channel_count: 4,
                ..BoardConfig::default()
            });
        };
        triggers.saved.update(update).unwrap();
        triggers.start_boards();
    }

    #[tokio::test]
    async fn a_board_named_after_its_port_is_tied_to_the_usb_port() {
        let (path, relays) = lcus_board();
        let (dir, triggers) = with_port(&path, BoardType::Lcus).await;
        old_board(&triggers);
        triggers.apply().await;
        let id = hash_id(BoardType::Lcus, "1-3");
        let board = triggers.board(&id).unwrap();
        assert_eq!(board.display_name.as_deref(), Some("Rack"));
        assert!(triggers.board("LCUS:/dev/ttyUSB0").is_err());
        triggers.test(&id, 2, true).await.unwrap();
        wait(&relays, 0b10);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_stranger_with_the_name_of_a_board_is_asked_once() {
        let (path, heard) = board(|_, _| Vec::new());
        let (dir, triggers) = with_port(&path, BoardType::Lcus).await;
        old_board(&triggers);
        let id = "LCUS:/dev/ttyUSB0";
        for _ in 0..3 {
            triggers.apply().await;
        }
        assert_eq!(heard.lock().1.len(), 1);
        assert!(triggers.board(id).is_ok(), "it may still come back");
        // The user, or plugging it in again, starts another try.
        triggers.reconnect(id).await.unwrap();
        assert_eq!(heard.lock().1.len(), 2);
        plug(&triggers, &path, BoardType::Lcus, "2");
        triggers.apply().await;
        assert_eq!(heard.lock().1.len(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn only_a_wanted_search_asks_strangers() {
        let (path, _) = lcus_board();
        let (dir, triggers) = with_port(&path, BoardType::Lcus).await;
        let searches = || match &triggers.hardware {
            Hardware::Mock(_, searches) => searches.load(Ordering::Relaxed),
            Hardware::Usb => unreachable!(),
        };
        triggers.devices(false).await.unwrap();
        for id in ["MOCK001", "LCUS:/dev/ttyUSB0"] {
            // The kind and the lasting id come from the board, not from the request.
            triggers
                .add(Some(id.into()), None, BoardType::Ftdi, 4, false, None)
                .await
                .unwrap();
        }
        assert_eq!(searches(), 0);
        let board = triggers.board(&hash_id(BoardType::Lcus, "1-3")).unwrap();
        assert_eq!(board.board_type, BoardType::Lcus);
        triggers.devices(true).await.unwrap();
        assert_eq!(searches(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_silent_board_is_an_error() {
        let (path, _) = board(|_, _| Vec::new());
        assert!(Link::open(&path, BoardType::Modbus).is_err());
        assert!(Link::open(&path, BoardType::Lcus).is_err());
    }
}
