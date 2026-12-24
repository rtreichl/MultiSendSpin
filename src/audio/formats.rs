//! Which audio formats a player can ask the server for.

use serde::Serialize;
use serde_json::{json, Value};

/// Used when the sound card does not say what it can do.
const FALLBACK_RATES: [u32; 4] = [192_000, 96_000, 48_000, 44_100];

#[derive(Clone, Debug, Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub supported_sample_rates: Vec<u32>,
    pub supported_bit_depths: Vec<u8>,
    pub max_channels: u8,
    pub preferred_sample_rate: u32,
    pub preferred_bit_depth: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format {
    pub codec: &'static str,
    pub rate: u32,
    /// Opus has no bit depth.
    pub depth: Option<u8>,
}

impl Format {
    pub fn id(&self) -> String {
        match self.depth {
            Some(depth) => format!("{}-{}-{depth}", self.codec, self.rate),
            None => format!("{}-{}", self.codec, self.rate),
        }
    }

    pub fn label(&self) -> String {
        label(self.codec, self.rate, self.depth)
    }
}

pub fn label(codec: &str, rate: u32, depth: Option<u8>) -> String {
    let depth = depth
        .map(|depth| format!(" {depth}-bit"))
        .unwrap_or_default();
    format!(
        "{} {}kHz{depth}",
        codec.to_uppercase(),
        f64::from(rate) / 1000.0
    )
}

/// Everything on offer for a device, best first within each codec.
fn catalog(capabilities: Option<&Capabilities>) -> Vec<Format> {
    let mut rates: Vec<u32> = capabilities
        .map(|c| {
            c.supported_sample_rates
                .iter()
                .copied()
                .filter(|rate| *rate >= 44_100)
                .collect()
        })
        .unwrap_or_default();
    if rates.is_empty() {
        rates = FALLBACK_RATES.into();
    }
    rates.sort_unstable_by(|a, b| b.cmp(a));
    rates.dedup();
    // The library decodes 16 and 24 bit. A card with 32 bit plays both without loss.
    let deep = capabilities.is_none_or(|c| c.supported_bit_depths.iter().any(|depth| *depth >= 24));
    let depths: &[u8] = if deep { &[24, 16] } else { &[16] };
    let mut formats = Vec::new();
    for codec in ["flac", "pcm"] {
        for rate in &rates {
            for depth in depths {
                formats.push(Format {
                    codec,
                    rate: *rate,
                    depth: Some(*depth),
                });
            }
        }
    }
    formats.push(Format {
        codec: "opus",
        rate: 48_000,
        depth: None,
    });
    formats
}

/// FLAC at up to 48 kHz: needs a quarter of the memory of 192 kHz, and music rarely has more.
fn default_format(formats: &[Format]) -> Format {
    let flac = || formats.iter().filter(|format| format.codec == "flac");
    *flac()
        .find(|format| format.rate <= 48_000)
        .or_else(|| flac().min_by_key(|format| format.rate))
        .expect("the catalog always has FLAC")
}

/// The format for a saved setting. Settings the device cannot do fall back to the default.
pub fn resolve(setting: Option<&str>, capabilities: Option<&Capabilities>) -> Format {
    let formats = catalog(capabilities);
    match setting.map(str::to_lowercase).as_deref() {
        // The list starts with the best FLAC format.
        Some("auto") => formats[0],
        Some(id) => formats
            .iter()
            .find(|format| format.id() == id || format.id().starts_with(&format!("{id}-")))
            .copied()
            .unwrap_or_else(|| default_format(&formats)),
        None => default_format(&formats),
    }
}

/// The list for the web UI.
pub fn options(capabilities: Option<&Capabilities>) -> Value {
    let formats = catalog(capabilities);
    let default = default_format(&formats);
    let mut options = vec![json!({
        "id": "auto",
        "label": "Auto (device native)",
        "description": format!("Follow the device: {}", formats[0].label()),
    })];
    options.extend(formats.iter().map(|format| {
        let basis = match format.codec {
            "flac" => "Lossless compressed",
            "pcm" => "Uncompressed",
            _ => "Lossy compressed",
        };
        let mark = if *format == default { " (default)" } else { "" };
        json!({ "id": format.id(), "label": format.label(), "description": format!("{basis}{mark}") })
    }));
    json!({ "formats": options, "defaultFormatId": default.id() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(rates: &[u32], depths: &[u8]) -> Capabilities {
        Capabilities {
            supported_sample_rates: rates.into(),
            supported_bit_depths: depths.into(),
            max_channels: 2,
            preferred_sample_rate: rates[0],
            preferred_bit_depth: depths[0],
        }
    }

    #[test]
    fn default_and_saved_formats() {
        let hires = card(&[44_100, 48_000, 96_000, 192_000], &[16, 24, 32]);
        assert_eq!(resolve(None, None).id(), "flac-48000-24");
        assert_eq!(resolve(None, Some(&hires)).id(), "flac-48000-24");
        assert_eq!(resolve(Some("auto"), Some(&hires)).id(), "flac-192000-24");
        assert_eq!(
            resolve(Some("pcm-96000-16"), Some(&hires)).id(),
            "pcm-96000-16"
        );
        // Older settings without a bit depth.
        assert_eq!(
            resolve(Some("flac-96000"), Some(&hires)).id(),
            "flac-96000-24"
        );
        assert_eq!(resolve(Some("opus-48000"), Some(&hires)).id(), "opus-48000");
        // Not decodable here, but the default of the C# version.
        assert_eq!(
            resolve(Some("pcm-192000-32"), Some(&hires)).id(),
            "flac-48000-24"
        );
        assert_eq!(resolve(Some("all"), Some(&hires)).id(), "flac-48000-24");
    }

    #[test]
    fn small_cards() {
        assert_eq!(
            resolve(None, Some(&card(&[44_100], &[16]))).id(),
            "flac-44100-16"
        );
        assert_eq!(
            resolve(None, Some(&card(&[96_000, 192_000], &[32]))).id(),
            "flac-96000-24"
        );
        assert_eq!(
            resolve(None, Some(&card(&[8_000], &[16]))).id(),
            "flac-48000-16"
        );
        assert_eq!(
            resolve(Some("auto"), Some(&card(&[44_100], &[16]))).label(),
            "FLAC 44.1kHz 16-bit"
        );
    }
}
