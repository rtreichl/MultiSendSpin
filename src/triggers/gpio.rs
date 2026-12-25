//! Relays on the GPIO header of a Raspberry Pi.

use std::path::PathBuf;

use gpiocdev::line::Value;
use gpiocdev::{Chip, Request};

use super::Driver;
use crate::config::GpioSettings;

/// The header chip of the Raspberry Pi 5, 4 and older models. Other chips switch power supplies
/// and LEDs of the Pi itself.
const HEADERS: [&str; 3] = ["pinctrl-rp1", "pinctrl-bcm2711", "pinctrl-bcm2835"];

pub fn check(settings: &GpioSettings) -> Result<(), &'static str> {
    let lines = &settings.lines;
    if !(1..=16).contains(&lines.len()) {
        return Err("Enter 1 to 16 GPIO lines, one per channel.");
    }
    if lines.iter().any(|line| !(0..=27).contains(line)) {
        return Err("GPIO lines must be Raspberry Pi header offsets from 0 to 27.");
    }
    if (1..lines.len()).any(|i| lines[..i].contains(&lines[i])) {
        return Err("Duplicate GPIO lines are not allowed.");
    }
    if settings.active_low.is_none() {
        return Err("Choose active high or active low for the GPIO board.");
    }
    Ok(())
}

/// Picks the chip from path, name and label of all that can be read. One chip can have two paths.
fn header(mut chips: Vec<(PathBuf, String, String)>) -> Result<PathBuf, String> {
    chips.retain(|(_, _, label)| HEADERS.contains(&label.as_str()));
    let Some((path, name, _)) = chips.first() else {
        return Err("No Raspberry Pi header chip found under /dev/gpiochip*.".into());
    };
    if chips.iter().any(|(_, other, _)| other != name) {
        return Err("Multiple Raspberry Pi header chips found. Map only the header chip.".into());
    }
    Ok(path.clone())
}

trait Line: Send {
    fn write(&self, high: bool) -> Result<(), String>;
}

impl Line for Request {
    fn write(&self, high: bool) -> Result<(), String> {
        self.set_lone_value(high.into())
            .map(|_| ())
            .map_err(|error| format!("Cannot switch a GPIO line: {error}"))
    }
}

pub struct Link {
    lines: Vec<Box<dyn Line>>,
    active_low: bool,
}

impl Link {
    pub fn open(settings: &GpioSettings) -> Result<Self, String> {
        check(settings)?;
        let chips = gpiocdev::chip::chips().map_err(|error| error.to_string())?;
        let chips = chips.into_iter().filter_map(|path| {
            let info = Chip::from_path(&path).and_then(|chip| chip.info()).ok()?;
            Some((path, info.name, info.label))
        });
        let chip = header(chips.collect())?;
        Self::open_with(settings, |line, high| {
            let request = Request::builder()
                .on_chip(&chip)
                .with_consumer("multisendspin")
                .with_line(line)
                .as_output(Value::from(high))
                .request();
            match request {
                Ok(request) => Ok(Box::new(request)),
                Err(error) => Err(format!(
                    "Cannot open GPIO line {line}. Check permissions and whether it is in use: {error}"
                )),
            }
        })
    }

    /// `open` gets a line and the level at which its relay is off.
    fn open_with(
        settings: &GpioSettings,
        open: impl Fn(u32, bool) -> Result<Box<dyn Line>, String>,
    ) -> Result<Self, String> {
        let active_low = settings.active_low == Some(true);
        let lines = settings.lines.iter();
        Ok(Self {
            lines: lines
                .map(|line| open(*line as u32, active_low))
                .collect::<Result<_, _>>()?,
            active_low,
        })
    }
}

impl Driver for Link {
    fn set(&mut self, _: u8, wanted: u16, changed: u16) -> Result<Option<String>, String> {
        for (channel, line) in self.lines.iter().enumerate() {
            if changed & (1 << channel) != 0 {
                let on = wanted & (1 << channel) != 0;
                line.write(on != self.active_low)?;
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn settings(lines: &[i64], active_low: bool) -> GpioSettings {
        GpioSettings {
            lines: lines.to_vec(),
            active_low: Some(active_low),
        }
    }

    #[test]
    fn refuses_wrong_wiring() {
        assert!(check(&settings(&[0, 27], false)).is_ok());
        for lines in [&[][..], &[17, 17], &[-1, 2], &[1, 28], &[1; 17]] {
            assert!(check(&settings(lines, false)).is_err(), "{lines:?}");
        }
        let mut undecided = settings(&[17], false);
        undecided.active_low = None;
        assert!(check(&undecided).is_err());
    }

    #[test]
    fn finds_the_header() {
        let chip = |number: u8, name: &str, label: &str| {
            let path = PathBuf::from(format!("/dev/gpiochip{number}"));
            (path, name.to_string(), label.to_string())
        };
        let found = header(vec![
            chip(1, "gpiochip1", "raspberrypi-exp-gpio"),
            chip(4, "gpiochip4", "pinctrl-rp1"),
        ]);
        assert_eq!(found, Ok("/dev/gpiochip4".into()));
        let found = header(vec![
            chip(0, "gpiochip0", "pinctrl-rp1"),
            chip(4, "gpiochip0", "pinctrl-rp1"),
        ]);
        assert_eq!(found, Ok("/dev/gpiochip0".into()));
        let two = header(vec![
            chip(0, "gpiochip0", "pinctrl-rp1"),
            chip(4, "gpiochip4", "pinctrl-rp1"),
        ]);
        assert!(two.unwrap_err().contains("Multiple"));
        assert!(header(Vec::new()).unwrap_err().contains("No Raspberry Pi"));
    }

    type Levels = Arc<Mutex<Vec<(u32, bool)>>>;

    /// Writes its level down. The last field shows whether it was released.
    struct Fake(u32, Levels, #[allow(dead_code)] Arc<()>);

    impl Line for Fake {
        fn write(&self, high: bool) -> Result<(), String> {
            self.1.lock().unwrap().push((self.0, high));
            Ok(())
        }
    }

    #[test]
    fn opens_off_and_switches_in_channel_order() {
        for active_low in [true, false] {
            let levels = Levels::default();
            let mut link = Link::open_with(&settings(&[27, 17], active_low), |line, high| {
                levels.lock().unwrap().push((line, high));
                Ok(Box::new(Fake(line, levels.clone(), Arc::default())))
            })
            .unwrap();
            let seen = || std::mem::take(&mut *levels.lock().unwrap());
            assert_eq!(seen(), [(27, active_low), (17, active_low)]);
            link.set(2, 0b10, 0b10).unwrap();
            assert_eq!(seen(), [(17, !active_low)]);
            link.set(2, 0b01, 0b11).unwrap();
            assert_eq!(seen(), [(27, !active_low), (17, active_low)]);
        }
    }

    #[test]
    fn a_used_line_releases_the_others() {
        let open = Arc::new(());
        let result = Link::open_with(&settings(&[17, 22], true), |line, _| match line {
            22 => Err("busy".into()),
            _ => Ok(Box::new(Fake(line, Levels::default(), open.clone()))),
        });
        assert_eq!(result.err().unwrap(), "busy");
        assert_eq!(Arc::strong_count(&open), 1);
    }
}
