//! Finds Music Assistant in the local network.

use std::collections::BTreeMap;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use tokio::sync::watch;

const SERVICE: &str = "_sendspin-server._tcp.local.";
const DEFAULT_PATH: &str = "/sendspin";

/// The addresses of every known server, by service name.
type Servers = BTreeMap<String, Vec<String>>;

pub struct Discovery(watch::Sender<Servers>);

impl Default for Discovery {
    fn default() -> Self {
        Self(watch::channel(Servers::new()).0)
    }
}

impl Discovery {
    /// The addresses to try, as soon as a server is known.
    pub async fn servers(&self) -> Vec<String> {
        let mut known = self.0.subscribe();
        let servers = known
            .wait_for(|servers| !servers.is_empty())
            .await
            .expect("the sender lives as long as the program");
        // Sorted by name, so all players try the same server first.
        servers.values().flatten().cloned().collect()
    }

    pub async fn run(&self) {
        let events = match ServiceDaemon::new().and_then(|daemon| {
            let events = daemon.browse(SERVICE)?;
            Ok((daemon, events))
        }) {
            Ok(events) => events,
            Err(error) => return tracing::error!("The search for servers failed: {error}"),
        };
        let (_daemon, events) = events;
        while let Ok(event) = events.recv_async().await {
            match event {
                ServiceEvent::ServiceResolved(service) => {
                    let path = service.get_property_val_str("path").unwrap_or(DEFAULT_PATH);
                    let mut addresses: Vec<_> = service
                        .get_addresses()
                        .iter()
                        .map(|address| address.to_ip_addr())
                        // Link-local IPv6 needs a network interface that a URL cannot name.
                        .filter(|address| match address {
                            std::net::IpAddr::V6(v6) => !v6.is_unicast_link_local(),
                            std::net::IpAddr::V4(_) => true,
                        })
                        .collect();
                    // IPv4 sorts first.
                    addresses.sort_unstable();
                    let urls: Vec<_> = addresses
                        .into_iter()
                        .map(|ip| {
                            format!(
                                "ws://{}{path}",
                                std::net::SocketAddr::new(ip, service.get_port())
                            )
                        })
                        .collect();
                    if urls.is_empty() {
                        continue;
                    }
                    self.0.send_if_modified(|servers| {
                        let new = servers.get(service.get_fullname()) != Some(&urls);
                        if new {
                            tracing::info!("Found server at {}", urls.join(", "));
                            servers.insert(service.get_fullname().into(), urls);
                        }
                        new
                    });
                }
                ServiceEvent::ServiceRemoved(_, name) => {
                    self.0
                        .send_if_modified(|servers| servers.remove(&name).is_some());
                }
                _ => {}
            }
        }
    }
}

/// Checks an address that the user typed and completes a missing path.
pub fn server_url(text: &str) -> Result<String, String> {
    let text = text.trim();
    let invalid =
        || format!("'{text}' is not a server address like ws://192.168.1.10:8927/sendspin");
    let (scheme, rest) = text.split_once("://").ok_or_else(invalid)?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if !matches!(scheme, "ws" | "wss") || host.is_empty() || text.contains(char::is_whitespace) {
        return Err(invalid());
    }
    let path = if path.is_empty() {
        &DEFAULT_PATH[1..]
    } else {
        path
    };
    Ok(format!("{scheme}://{host}/{path}"))
}

#[cfg(test)]
mod tests {
    use super::server_url;

    #[test]
    fn typed_addresses() {
        assert_eq!(
            server_url(" ws://ma:8927 ").unwrap(),
            "ws://ma:8927/sendspin"
        );
        assert_eq!(server_url("wss://ma/x/y").unwrap(), "wss://ma/x/y");
        for wrong in ["", "192.168.1.10", "http://ma:8095", "ws://", "ws://a b/"] {
            assert!(server_url(wrong).is_err(), "{wrong}");
        }
    }
}
