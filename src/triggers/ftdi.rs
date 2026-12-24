//! Relay boards with an FTDI FT245 chip, for example from Denkovi. Every relay hangs on one data pin.

use std::time::Duration;

use nusb::transfer::{Bulk, ControlIn, ControlOut, ControlType, Out, Recipient};
use nusb::{Endpoint, Interface, MaybeFuture};

use super::Found;
use crate::config::BoardType;

const VENDOR: u16 = 0x0403;
const PRODUCT: u16 = 0x6001;
const TIMEOUT: Duration = Duration::from_secs(1);

// The vendor requests of the chip, see drivers/usb/serial/ftdi_sio.h in Linux.
const RESET: u8 = 0;
const SET_BAUD_RATE: u8 = 3;
const SET_LATENCY: u8 = 9;
const SET_BIT_MODE: u8 = 0x0b;
const READ_PINS: u8 = 0x0c;

const CHIP: u16 = 0;
const PURGE_RX: u16 = 1;
const PURGE_TX: u16 = 2;
/// The divisor 312.5 of 3 MHz.
const BAUD_9600: u16 = 0x4138;
/// Synchronous bit-bang mode with all eight pins as outputs.
const ALL_PINS_OUT: u16 = 0x04ff;

pub fn list() -> Result<Vec<Found>, String> {
    let devices: Vec<_> = nusb::list_devices()
        .wait()
        .map_err(|error| format!("USB devices cannot be listed: {error}"))?
        .filter(|device| device.vendor_id() == VENDOR && device.product_id() == PRODUCT)
        // The same chip family is in many serial adapters.
        .filter(|device| device.product_string().is_none_or(|p| p.contains("FT245")))
        .collect();
    let serials: Vec<_> = devices.iter().map(|d| usable(d.serial_number())).collect();
    Ok(devices
        .iter()
        .zip(&serials)
        .map(|(device, serial)| {
            let port = device
                .sysfs_path()
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let unique = serial.is_some() && serials.iter().filter(|s| *s == serial).count() == 1;
            let file = format!(
                "/dev/bus/usb/{:03}/{:03}",
                device.busnum(),
                device.device_address()
            );
            let access = std::fs::File::options().read(true).write(true).open(&file);
            Found {
                id: match serial {
                    Some(serial) if unique => serial_id(serial),
                    _ => port_id(&port),
                },
                port_id: Some(port_id(&port)),
                kind: BoardType::Ftdi,
                description: device.product_string().unwrap_or("FTDI relay board").into(),
                channels: 8,
                channels_known: false,
                path_based: !unique,
                access_error: access.err().map(|error| format!("{file}: {error}")),
                plugged: format!("{port}/{}", device.device_address()),
                serial: serial.clone(),
                usb_path: Some(port),
                usb: Some(device.clone()),
            }
        })
        .collect())
}

fn usable(serial: Option<&str>) -> Option<String> {
    serial.filter(|s| !s.trim().is_empty()).map(String::from)
}

fn serial_id(serial: &str) -> String {
    let hex: String = serial.bytes().map(|b| format!("{b:02X}")).collect();
    format!("FTDISN:{hex}")
}

/// `port` looks like `1-3.2`.
fn port_id(port: &str) -> String {
    let hash = format!("{:X}", md5::compute(port));
    format!("FTDI:{}", &hash[..8])
}

/// Which pins are high when these channels are on. Denkovi boards with four relays use every second pin.
pub fn pins(channel_count: u8, channels: u16) -> u8 {
    if channel_count == 4 {
        (0..4)
            .filter(|channel| channels & (1 << channel) != 0)
            .fold(0, |pins, channel| pins | 1 << (2 * channel + 1))
    } else {
        channels as u8
    }
}

pub struct Link {
    interface: Interface,
    out: Endpoint<Bulk, Out>,
}

impl Link {
    /// Takes the chip over from the serial driver of the kernel. `set` must follow.
    pub fn open(device: &nusb::DeviceInfo) -> Result<Self, String> {
        let handle = device
            .open()
            .wait()
            .map_err(|error| format!("The relay board cannot be opened: {error}"))?;
        let interface = handle
            .detach_and_claim_interface(0)
            .wait()
            .map_err(|error| format!("The relay board is used by another program: {error}"))?;
        let out = interface
            .endpoint::<Bulk, Out>(0x02)
            .map_err(|error| format!("The relay board has no output: {error}"))?;
        let link = Self { interface, out };
        link.request("reset", RESET, CHIP)?;
        link.request("latency", SET_LATENCY, 2)?;
        link.request("speed", SET_BAUD_RATE, BAUD_9600)?;
        link.request("pin mode", SET_BIT_MODE, ALL_PINS_OUT)?;
        Ok(link)
    }

    /// An error means that the board is gone. When it only reads back something else, that is
    /// returned as a warning: opening it again would reset the relays over and over.
    pub fn set(&mut self, pins: u8, used: u8) -> Result<Option<String>, String> {
        // The chip answers every byte with one. Nobody reads them, so they must not pile up.
        self.request("clear", RESET, PURGE_RX)?;
        self.request("clear", RESET, PURGE_TX)?;
        self.out
            .transfer_blocking(vec![pins].into(), TIMEOUT)
            .status
            .map_err(|error| format!("Switching the relays failed: {error}"))?;
        let mut actual = pins;
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(5));
            match self.read_pins() {
                Ok(value) if value & used == pins & used => return Ok(None),
                Ok(value) => actual = value,
                Err(error) => return Ok(Some(format!("The relays cannot be checked: {error}"))),
            }
        }
        Ok(Some(format!(
            "The relays may be wrong: pins are {actual:#04x} instead of {pins:#04x}"
        )))
    }

    fn read_pins(&self) -> Result<u8, String> {
        let request = ControlIn {
            control_type: ControlType::Vendor,
            recipient: Recipient::Device,
            request: READ_PINS,
            value: 0,
            index: 0,
            length: 1,
        };
        let answer = self.interface.control_in(request, TIMEOUT).wait();
        let answer = answer.map_err(|error| error.to_string())?;
        answer.first().copied().ok_or("empty answer".into())
    }

    fn request(&self, step: &str, request: u8, value: u16) -> Result<(), String> {
        let request = ControlOut {
            control_type: ControlType::Vendor,
            recipient: Recipient::Device,
            request,
            value,
            index: 0,
            data: &[],
        };
        self.interface
            .control_out(request, TIMEOUT)
            .wait()
            .map_err(|error| format!("The relay board refused a command ({step}): {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wrong pin would switch the wrong amplifier.
    #[test]
    fn channels_to_pins() {
        let four: Vec<_> = (0..4).map(|channel| pins(4, 1 << channel)).collect();
        assert_eq!(four, [0x02, 0x08, 0x20, 0x80]);
        let eight: Vec<_> = (0..8).map(|channel| pins(8, 1 << channel)).collect();
        assert_eq!(eight, [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80]);
        assert_eq!(pins(4, 0b1111), 0xaa);
        assert_eq!(pins(8, 0), 0);
    }

    /// Saved assignments of the C# version only fit when the ids are the same.
    #[test]
    fn ids_match_the_baseline() {
        assert_eq!(serial_id("AQ02IRSH"), "FTDISN:4151303249525348");
        // printf 1-3.2 | md5sum
        assert_eq!(port_id("1-3.2"), PORT_1_3_2);
    }

    const PORT_1_3_2: &str = "FTDI:C4A8FC00";
}
