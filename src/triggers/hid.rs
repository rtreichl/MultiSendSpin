//! USB HID relay boards, often sold as `USBRelay8`. They take one command per relay.
//!
//! The reports go over the USB device itself instead of /dev/hidraw, so a container needs the same
//! access as for the FTDI boards and also sees a board that is plugged in later.

use std::collections::HashMap;
use std::time::Duration;

use nusb::transfer::{ControlIn, ControlOut, ControlType, Recipient};
use nusb::{Interface, MaybeFuture};
use parking_lot::Mutex;

use super::{every_channel, Driver, Found, Port};
use crate::config::{BoardConfig, BoardType};

// Free ids that all hobby projects with this USB software share.
const VENDOR: u16 = 0x16c0;
const PRODUCT: u16 = 0x05df;
const TIMEOUT: Duration = Duration::from_secs(1);

const GET_REPORT: u8 = 0x01;
const SET_REPORT: u8 = 0x09;
/// A feature report without a number.
const FEATURE: u16 = 0x0300;

/// Serial numbers that were read, by plugging. Reading takes the board from other programs.
static SERIALS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

pub fn find(devices: &[nusb::DeviceInfo], boards: &[BoardConfig]) -> Vec<Found> {
    let mut found: Vec<_> = devices
        .iter()
        .filter(|device| device.vendor_id() == VENDOR && device.product_id() == PRODUCT)
        .map(|device| {
            let path = std::fs::canonicalize(device.sysfs_path())
                .unwrap_or_else(|_| device.sysfs_path().into());
            let path = path.to_string_lossy();
            let port = path.rsplit('/').next().unwrap_or_default();
            let known = device.product_string().and_then(channels);
            Found {
                id: id(&path),
                port_id: None,
                kind: BoardType::UsbHid,
                serial: None,
                description: device
                    .product_string()
                    .unwrap_or("USB HID relay board")
                    .into(),
                channels: known.unwrap_or(8),
                channels_known: known.is_some(),
                path_based: true,
                access_error: super::usb_access_error(device),
                plugged: format!("{port}/{}", device.device_address()),
                usb_path: Some(port.into()),
                port: Port::Hid(device.clone()),
                lasting: None,
            }
        })
        .collect();
    if boards.iter().any(|board| is_old(&board.board_id)) {
        let names = old_names(found.iter().map(read_serial).collect());
        for (board, name) in found.iter_mut().zip(names) {
            if boards.iter().all(|other| other.board_id != board.id) {
                board.port_id = name;
                board.lasting = Some(board.id.clone());
            }
        }
    }
    found
}

fn read_serial(board: &Found) -> Option<String> {
    let mut known = SERIALS.lock();
    let known = known.get_or_insert_default();
    if let Some(serial) = known.get(&board.plugged) {
        return Some(serial.clone());
    }
    let Port::Hid(device) = &board.port else {
        return None;
    };
    let read = Link::claim(device).and_then(|link| link.report());
    let read = read.map_err(|error| tracing::debug!("Serial number of a HID board: {error}"));
    let serial = serial(&read.ok()?)?;
    known.insert(board.plugged.clone(), serial.clone());
    Some(serial)
}

/// `device` is the real path of the USB device below /sys.
fn id(device: &str) -> String {
    let from_bus = device.find("/usb").map_or(device, |at| &device[at + 1..]);
    let port = device.rsplit('/').next().unwrap_or_default();
    let hash = format!("{:X}", md5::compute(format!("{from_bus}/{port}")));
    format!("HID:{}", &hash[..8])
}

/// The report starts with five characters.
fn serial(report: &[u8]) -> Option<String> {
    let printable = report
        .iter()
        .take(5)
        .filter(|byte| (b' '..=b'~').contains(byte));
    let serial: String = printable.map(|byte| char::from(*byte)).collect();
    Some(serial).filter(|serial| !serial.is_empty())
}

/// Old versions named a board after its serial number instead of its USB port.
fn is_old(id: &str) -> bool {
    id.strip_prefix("HID:")
        .is_some_and(|id| id.len() != 8 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// The old ids. Many boards are sold with the same serial number, which then names none of them.
fn old_names(serials: Vec<Option<String>>) -> Vec<Option<String>> {
    let unique = |serial: &&String| serials.iter().flatten().filter(|s| s == serial).count() == 1;
    let name = |serial: &Option<String>| {
        let serial = serial.as_ref().filter(unique)?;
        Some(format!("HID:{serial}"))
    };
    serials.iter().map(name).collect()
}

fn channels(product: &str) -> Option<u8> {
    let name = product.to_ascii_lowercase();
    let count = name
        .strip_prefix("usbrelay")
        .or(name.strip_prefix("hidrelay"))?;
    count.parse().ok().filter(|count| (1..=16).contains(count))
}

fn command(channel: u8, on: bool) -> [u8; 8] {
    [if on { 0xff } else { 0xfd }, channel, 0, 0, 0, 0, 0, 0]
}

pub struct Link(Interface);

impl Link {
    /// Takes the board over from the HID driver of the kernel.
    fn claim(device: &nusb::DeviceInfo) -> Result<Self, String> {
        let handle = device
            .open()
            .wait()
            .map_err(|error| format!("The relay board cannot be opened: {error}"))?;
        let interface = handle
            .detach_and_claim_interface(0)
            .wait()
            .map_err(|error| format!("The relay board is used by another program: {error}"))?;
        Ok(Self(interface))
    }

    pub fn open(device: &nusb::DeviceInfo) -> Result<Self, String> {
        let link = Self::claim(device)?;
        // Another device with the same shared ids must not get relay commands.
        link.relays()
            .map_err(|error| format!("The device does not answer like a relay board: {error}"))?;
        Ok(link)
    }

    /// The serial number and at the end one bit per relay.
    fn report(&self) -> Result<Vec<u8>, String> {
        let request = ControlIn {
            control_type: ControlType::Class,
            recipient: Recipient::Interface,
            request: GET_REPORT,
            value: FEATURE,
            index: 0,
            length: 8,
        };
        let answer = self.0.control_in(request, TIMEOUT).wait();
        answer.map_err(|error| error.to_string())
    }

    fn relays(&self) -> Result<u8, String> {
        let report = self.report()?;
        report.get(7).copied().ok_or("short answer".into())
    }
}

impl Driver for Link {
    fn set(
        &mut self,
        channel_count: u8,
        wanted: u16,
        changed: u16,
    ) -> Result<Option<String>, String> {
        for channel in (0..channel_count).filter(|channel| changed & (1 << channel) != 0) {
            let request = ControlOut {
                control_type: ControlType::Class,
                recipient: Recipient::Interface,
                request: SET_REPORT,
                value: FEATURE,
                index: 0,
                data: &command(channel + 1, wanted & (1 << channel) != 0),
            };
            self.0
                .control_out(request, TIMEOUT)
                .wait()
                .map_err(|error| format!("Switching the relays failed: {error}"))?;
        }
        Ok(match self.relays() {
            Ok(actual) => {
                // The answer has room for eight relays.
                let used = every_channel(channel_count) as u8;
                let wanted = wanted as u8;
                (actual & used != wanted & used).then(|| {
                    format!("The relays may be wrong: {actual:#010b} instead of {wanted:#010b}")
                })
            }
            Err(error) => Some(format!("The relays cannot be checked: {error}")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Saved assignments of the C# version only fit when the ids are the same.
    #[test]
    fn ids_match_the_baseline() {
        // printf usb1/1-1/1-1 | md5sum; the C# version hashes the path up to the interface.
        let golden = "HID:3D5DF673";
        assert_eq!(id("/sys/devices/platform/vhci_hcd.0/usb1/1-1"), golden);
        assert_eq!(id("/sys/devices/pci0000:00/0000:00:14.0/usb1/1-1"), golden);
        let pi =
            "/sys/devices/platform/axi/1000120000.pcie/1f00300000.usb/xhci-hcd.1/usb3/3-2/3-2.1";
        // printf usb3/3-2/3-2.1/3-2.1 | md5sum
        assert_eq!(id(pi), "HID:B5F96A62");
    }

    #[test]
    fn old_ids_are_the_serial_number() {
        assert_eq!(serial(b"QAAMZ\0\0\x05"), Some("QAAMZ".into()));
        // The C# version leaves out what cannot be printed.
        assert_eq!(serial(b"A\x01B\xffC\0\0\0"), Some("ABC".into()));
        assert_eq!(serial(&[0; 8]), None);
        assert!(is_old("HID:QAAMZ"));
        assert!(!is_old("HID:3D5DF673"));
        assert!(!is_old("LCUS:/dev/ttyUSB0"));
    }

    #[test]
    fn only_a_unique_serial_number_names_a_board() {
        let some = |text: &str| Some(text.to_string());
        let names = old_names(vec![some("QAAMZ"), some("SAME1"), None, some("SAME1")]);
        assert_eq!(names, [some("HID:QAAMZ"), None, None, None]);
    }

    #[test]
    fn the_product_name_tells_the_channels() {
        assert_eq!(channels("USBRelay4"), Some(4));
        assert_eq!(channels("hidrelay16"), Some(16));
        assert_eq!(channels("USBRelay17"), None);
        assert_eq!(channels("USBRelay"), None);
        assert_eq!(channels("Gamepad 4"), None);
    }

    #[test]
    fn commands() {
        assert_eq!(command(1, true), [0xff, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(command(8, false), [0xfd, 8, 0, 0, 0, 0, 0, 0]);
    }
}
