//! Where the program runs and what the environment variables ask for.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

const HAOS_OPTIONS: &str = "/data/options.json";

pub struct Env {
    pub haos: bool,
    /// Simulated devices instead of PulseAudio, for work without sound cards.
    pub mock: bool,
    /// Suspends and resumes the sound cards once at the start.
    pub reset_sinks: bool,
    pub config_dir: PathBuf,
    pub web_root: PathBuf,
    pub port: u16,
    /// Optional stand-alone password. Ingress provides its own authentication.
    pub password: Option<String>,
    /// The only other computer that may open the stand-alone web UI, `ANY` for all, or why the setting is ignored.
    pub proxy: Result<Option<Ipv4Addr>, &'static str>,
    /// For MQTT brokers on other computers.
    pub mqtt_tls: bool,
    /// Filter directive for our own modules: debug, info, warn or error.
    pub log_level: &'static str,
    pub version: String,
    pub build: String,
}

impl Env {
    pub fn detect() -> Self {
        let haos = Path::new(HAOS_OPTIONS).exists() || var("SUPERVISOR_TOKEN").is_some();
        let options: serde_json::Value = std::fs::read(HAOS_OPTIONS)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let level = options["log_level"].as_str().map(String::from);
        Self {
            haos,
            mock: var("MOCK_HARDWARE")
                .is_some_and(|value| matches!(value.to_lowercase().as_str(), "true" | "1" | "yes")),
            reset_sinks: options["reset_sinks"].as_bool().unwrap_or(true)
                && !switched_off("RESET_SINKS"),
            config_dir: match var("CONFIG_PATH") {
                _ if haos => "/data".into(),
                Some(path) => path.into(),
                None => "/app/config".into(),
            },
            web_root: var("WEB_ROOT").unwrap_or("/app/wwwroot".into()).into(),
            port: var("WEB_PORT")
                .and_then(|port| port.parse().ok())
                .unwrap_or(8096),
            password: if haos { None } else { var("WEB_PASSWORD") },
            proxy: if haos {
                Ok(None)
            } else {
                trusted_proxy(var("TRUSTED_PROXY"), var("WEB_PASSWORD").is_some())
            },
            mqtt_tls: !switched_off("MQTT_TLS"),
            log_level: match level
                .or(var("LOG_LEVEL"))
                .unwrap_or_default()
                .to_lowercase()
                .as_str()
            {
                "trace" | "debug" => "debug",
                "warn" | "warning" => "warn",
                "error" | "critical" => "error",
                _ => "info",
            },
            version: var("APP_VERSION").unwrap_or(env!("CARGO_PKG_VERSION").into()),
            build: var("APP_BUILD_SHA").unwrap_or("unknown".into()),
        }
    }

    pub fn name(&self) -> &'static str {
        if self.haos {
            "haos"
        } else {
            "standalone"
        }
    }

    pub fn web_address(&self) -> Ipv4Addr {
        if self.haos || matches!(self.proxy, Ok(Some(_))) {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        }
    }

    pub fn public_web_url(&self) -> Option<String> {
        if self.haos {
            return None;
        }
        var("WEB_URL").filter(|url| {
            url.strip_prefix("https://")
                .is_some_and(|host| !host.is_empty())
        })
    }
}

/// Stands for every other computer.
pub const ANY: Ipv4Addr = Ipv4Addr::UNSPECIFIED;

fn trusted_proxy(
    address: Option<String>,
    password: bool,
) -> Result<Option<Ipv4Addr>, &'static str> {
    let Some(address) = address else {
        return Ok(None);
    };
    if !password {
        return Err("it needs WEB_PASSWORD, too");
    }
    if address.trim() == "any" {
        return Ok(Some(ANY));
    }
    let address = address.trim().parse();
    address.map(Some).map_err(|_| "it is not one IPv4 address")
}

fn switched_off(name: &str) -> bool {
    var(name).is_some_and(|value| matches!(value.to_lowercase().as_str(), "false" | "0" | "no"))
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_counts_only_with_a_password_and_as_a_single_address() {
        let proxy = |address: &str, password| trusted_proxy(Some(address.into()), password);
        assert_eq!(trusted_proxy(None, true), Ok(None));
        assert_eq!(trusted_proxy(None, false), Ok(None));
        let address = Ipv4Addr::new(192, 0, 2, 5);
        assert_eq!(proxy("192.0.2.5", true), Ok(Some(address)));
        assert_eq!(proxy(" 192.0.2.5 ", true), Ok(Some(address)));
        assert!(proxy("192.0.2.5", false).is_err());
        assert_eq!(proxy("any", true), Ok(Some(ANY)));
        assert!(proxy("any", false).is_err());
        for wrong in [
            "proxy.example",
            "192.0.2.0/24",
            "192.0.2.5:443",
            "192.0.2.5,192.0.2.6",
        ] {
            assert!(proxy(wrong, true).is_err(), "{wrong}");
        }
    }
}
