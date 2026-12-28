//! Tells Home Assistant what is going on and takes its commands, over an MQTT broker. Home Assistant
//! finds everything by itself (MQTT discovery).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use rumqttc::{
    AsyncClient, ClientError, ConnectReturnCode, Event, LastWill, MqttOptions, Outgoing, Packet,
    QoS, SubscribeFilter, SubscribeReasonCode, Transport,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};

use crate::app::App;
use crate::config::{new_id, YamlFile};
use crate::error::{Error, Result};
use crate::update;

const RETRY: Duration = Duration::from_secs(5);
const SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(10);
const NO_TRUSTED_CERTIFICATES: &str = "No trusted certificates are available for the MQTT broker.";

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    /// Home Assistant knows this program by it.
    pub instance_id: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 1883,
            username: String::new(),
            password: String::new(),
            instance_id: String::new(),
        }
    }
}

#[derive(Default)]
struct Status {
    connected: bool,
    error: Option<String>,
}

pub struct Mqtt {
    saved: YamlFile<Settings>,
    status: Mutex<Status>,
    changed: watch::Sender<()>,
}

/// What the web UI sends. A password that is left out stays as it is.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    enabled: bool,
    host: String,
    port: u32,
    #[serde(default)]
    username: String,
    password: Option<String>,
}

impl Mqtt {
    pub fn new(dir: &Path) -> Self {
        Self {
            saved: YamlFile::load_private(dir, "mqtt.yaml"),
            status: Default::default(),
            changed: watch::Sender::new(()),
        }
    }

    pub fn view(&self) -> Value {
        let settings = self.saved.read(Clone::clone);
        let status = self.status.lock();
        json!({
            "enabled": settings.enabled,
            "host": settings.host,
            "port": settings.port,
            "username": settings.username,
            "hasPassword": !settings.password.is_empty(),
            "connected": status.connected,
            "errorMessage": status.error,
        })
    }

    pub fn change(&self, change: Change) -> Result<()> {
        let host = change.host.trim();
        if change.enabled && host.is_empty() {
            return Err(Error::bad_request("Enter the address of the MQTT broker."));
        }
        if host.contains(['/', ' ', '@']) {
            return Err(Error::bad_request(
                "Enter only the name or IP address of the MQTT broker, without mqtt:// or a user.",
            ));
        }
        let port = u16::try_from(change.port).ok().filter(|port| *port > 0);
        let port = port.ok_or(Error::bad_request("Port must be between 1 and 65535."))?;
        let moved = |settings: &Settings| settings.host != host || settings.port != port;
        let has_password = |settings: &Settings| !settings.password.is_empty();
        if change.password.is_none()
            && !change.username.is_empty()
            && self.saved.read(|old| moved(old) && has_password(old))
        {
            return Err(Error::bad_request(
                "Enter the password again, because the address or port is a different one.",
            ));
        }
        self.saved.update(|settings| {
            if moved(settings) {
                // Otherwise anybody could have it sent to a computer of their own.
                settings.password.clear();
            }
            settings.enabled = change.enabled;
            settings.host = host.into();
            settings.port = port;
            settings.username = change.username;
            if let Some(password) = change.password {
                settings.password = password;
            }
            if settings.instance_id.is_empty() {
                settings.instance_id = new_id();
            }
        })?;
        self.changed.send_replace(());
        Ok(())
    }

    pub async fn run(&self, app: &Arc<App>) {
        let mut changed = self.changed.subscribe();
        loop {
            changed.borrow_and_update();
            let settings = self.saved.read(Clone::clone);
            if settings.enabled {
                tokio::select! {
                    () = self.session(app, &settings) => {}
                    _ = changed.changed() => {}
                }
            } else {
                let _ = changed.changed().await;
            }
            // Dropping the connection makes the broker say "offline".
            *self.status.lock() = Status::default();
        }
    }

    /// Never ends by itself.
    async fn session(&self, app: &Arc<App>, settings: &Settings) {
        // Adding and removing an entity in Home Assistant loses what the user changed there, so
        // nothing is said before all players are known.
        while app.startup()["complete"] != true {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let short: String = settings.instance_id.chars().take(8).collect();
        let id = format!("multisendspin_{short}");
        let reconnect = async {
            loop {
                let error = match broker_options(
                    &id,
                    settings,
                    app.env.mqtt_tls,
                    rustls_native_certs::load_native_certs,
                ) {
                    Ok(options) => self.connection(app, &settings.host, &id, options).await,
                    Err(error) => error.into(),
                };
                if self.set_status(false, Some(error.clone())) {
                    tracing::warn!("MQTT broker {}: {error}", settings.host);
                }
                tokio::time::sleep(RETRY).await;
            }
        };
        tokio::join!(reconnect, app.updates.watch(&app.env));
    }

    async fn connection(
        &self,
        app: &Arc<App>,
        broker: &str,
        id: &str,
        options: MqttOptions,
    ) -> String {
        let (client, mut events) = AsyncClient::new(options, 100);
        let (inbox, commands) = mpsc::unbounded_channel();
        let filters = [
            format!("homeassistant/+/{id}/+/config"),
            format!("{}/#", base(id)),
        ];
        let count = filters.len();
        if let Err(error) = client
            .subscribe_many(filters.map(|filter| SubscribeFilter::new(filter, QoS::AtLeastOnce)))
            .await
        {
            return error.to_string();
        }
        let subscribed = async {
            let mut subscription = None;
            loop {
                match events.poll().await.map_err(|error| explain(&error))? {
                    Event::Outgoing(Outgoing::Subscribe(packet_id)) => {
                        subscription = Some(packet_id)
                    }
                    Event::Incoming(Packet::SubAck(ack)) if subscription == Some(ack.pkid) => {
                        if ack.return_codes.len() == count
                            && ack
                                .return_codes
                                .iter()
                                .all(|code| matches!(code, SubscribeReasonCode::Success(_)))
                        {
                            return Ok(None);
                        }
                        // The states can still be sent, only nothing can be switched.
                        return Ok(Some(
                            "The MQTT broker rejected the subscriptions.".to_string(),
                        ));
                    }
                    Event::Incoming(Packet::Publish(message)) => {
                        let _ = inbox.send(message);
                    }
                    _ => {}
                }
            }
        };
        let rejected = match tokio::time::timeout(SUBSCRIBE_TIMEOUT, subscribed).await {
            Err(_) => return "The MQTT broker did not acknowledge the subscriptions.".into(),
            Ok(Err(error)) => return error,
            Ok(Ok(rejected)) => rejected,
        };
        tracing::info!("Connected to the MQTT broker {broker}");
        if let Some(error) = &rejected {
            tracing::warn!("MQTT broker {broker}: {error}");
        }
        self.set_status(true, rejected);

        let listen = async {
            loop {
                match events.poll().await {
                    Ok(Event::Incoming(Packet::Publish(message))) => {
                        let _ = inbox.send(message);
                    }
                    Ok(_) => {}
                    Err(error) => return explain(&error),
                }
            }
        };
        tokio::select! {
            error = listen => error,
            result = self.talk(app, id, &client, commands) => result.unwrap_err().to_string(),
        }
    }

    /// Returns whether the error is a new one.
    fn set_status(&self, connected: bool, error: Option<String>) -> bool {
        let mut status = self.status.lock();
        let new = error != status.error;
        *status = Status { connected, error };
        new
    }

    async fn talk(
        &self,
        app: &Arc<App>,
        id: &str,
        client: &AsyncClient,
        mut commands: mpsc::UnboundedReceiver<rumqttc::Publish>,
    ) -> std::result::Result<(), ClientError> {
        let mut sent = Messages::new();
        let url = app.env.public_web_url();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        let clear = |topic: String| client.publish(topic, QoS::AtLeastOnce, true, "");
        let online = availability(id);
        loop {
            let now = messages(
                id,
                &app.env.version,
                url.as_deref(),
                app.updates.status().as_ref(),
                &app.players.views(app),
                &app.triggers.status(|sink| app.devices.label(sink)),
            );
            // Announce online only after the subscriptions and initial retained state.
            for (topic, payload) in now
                .iter()
                .filter(|(topic, _)| *topic != &online)
                .chain(now.get_key_value(&online))
            {
                if sent.get(topic) != Some(payload) {
                    client
                        .publish(topic, QoS::AtLeastOnce, true, payload.as_str())
                        .await?;
                }
            }
            for topic in sent.keys().filter(|topic| !now.contains_key(*topic)) {
                clear(topic.clone()).await?;
            }
            sent = now;
            // The broker can send retained messages as soon as the subscriptions take effect.
            // Compare them with the current snapshot before clearing anything.
            loop {
                tokio::select! {
                    Some(message) = commands.recv() => {
                        let reaction = react(id, &app.triggers.status(|_| String::new()), &sent,
                            &message.topic, &message.payload, message.retain);
                        match reaction {
                            Reaction::Nothing => {}
                            Reaction::Clear => clear(message.topic).await?,
                            reaction => obey(app, reaction),
                        }
                    }
                    _ = tick.tick() => break,
                }
            }
        }
    }
}

fn broker_options(
    id: &str,
    settings: &Settings,
    tls: bool,
    load_certs: impl FnOnce() -> rustls_native_certs::CertificateResult,
) -> std::result::Result<MqttOptions, &'static str> {
    // Resolve localhost to a literal so cleartext can never leave the loopback interface.
    let host = if settings.host.eq_ignore_ascii_case("localhost") {
        "127.0.0.1"
    } else {
        &settings.host
    };
    let mut options = MqttOptions::new(id, host, settings.port);
    let local = host
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback());
    if tls && !local {
        let mut roots = rustls::RootCertStore::empty();
        let native = load_certs();
        roots.add_parsable_certificates(native.certs);
        if roots.is_empty() {
            return Err(NO_TRUSTED_CERTIFICATES);
        }
        // ring builds with the existing cross toolchain and supports the broker TLS versions.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let config = rustls::ClientConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()
            .expect("ring supports the default TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        options.set_transport(Transport::tls_with_config(config.into()));
    }
    options.set_keep_alive(Duration::from_secs(30));
    options.set_last_will(LastWill::new(
        availability(id),
        "offline",
        QoS::AtLeastOnce,
        true,
    ));
    if !settings.username.is_empty() {
        options.set_credentials(&settings.username, &settings.password);
    }
    Ok(options)
}

fn explain(error: &rumqttc::ConnectionError) -> String {
    use rumqttc::ConnectionError::*;
    match error {
        ConnectionRefused(
            ConnectReturnCode::BadUserNamePassword | ConnectReturnCode::NotAuthorized,
        ) => "The user name or password is wrong.".into(),
        ConnectionRefused(code) => format!("The broker refused the connection: {code:?}"),
        Io(error) => format!("Cannot connect: {error}"),
        NetworkTimeout | FlushTimeout => "Cannot connect: no answer".into(),
        error => error.to_string(),
    }
}

/// Only starts what takes time, so that a slow relay board does not hold up everything else.
fn obey(app: &Arc<App>, reaction: Reaction) {
    let app = app.clone();
    match reaction {
        Reaction::Restart => {
            tracing::info!("Home Assistant asks for a restart");
            tokio::spawn(async move { app.restart().await });
        }
        Reaction::Update => {
            tokio::spawn(async move { app.updates.install(&app.env).await });
        }
        Reaction::Hold { board, channel, on } => match app.triggers.hold(&board, channel, on) {
            Ok(switched) => {
                tokio::spawn(switched);
            }
            Err(error) => tracing::warn!("Relay {channel} of board '{board}': {error}"),
        },
        Reaction::Clear | Reaction::Nothing => {}
    }
}

/// Topic and payload of everything Home Assistant shall know. The broker keeps them all.
type Messages = BTreeMap<String, String>;

fn base(id: &str) -> String {
    format!("multisendspin/{id}")
}

fn availability(id: &str) -> String {
    format!("{}/availability", base(id))
}

/// Topics and ids may only contain some characters.
fn slug(text: &str) -> String {
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '-';
    text.replace(|c| !allowed(c), "_")
}

fn relay_object(board: &Value, channel: &Value) -> String {
    let board = board["boardId"].as_str().unwrap_or_default();
    format!("relay_{}_{channel}", slug(board))
}

fn messages(
    id: &str,
    version: &str,
    url: Option<&str>,
    update: Option<&update::Status>,
    players: &[Value],
    triggers: &Value,
) -> Messages {
    let base = base(id);
    let mut messages = Messages::from([(availability(id), "online".to_string())]);
    let mut device = json!({
        "identifiers": [id],
        "name": "MultiSendSpin",
        "model": "Multi-Room Audio",
        "sw_version": version,
    });
    if let Some(url) = url {
        device["configuration_url"] = url.into();
    }
    // `part` tells the entities apart that belong to the same thing.
    let mut entity = |component: &str, object: &str, part: &str, name: &str, more: Value| {
        let mut config = json!({
            "name": name,
            "unique_id": format!("{id}_{object}{part}"),
            "availability_topic": availability(id),
            "device": device,
            "origin": { "name": "MultiSendSpin", "sw_version": version },
        });
        for (key, value) in more.as_object().into_iter().flatten() {
            config[key] = value.clone();
        }
        if object == "running" {
            // Otherwise it would be "unavailable" instead of "not running".
            config.as_object_mut().unwrap().remove("availability_topic");
        }
        messages.insert(
            format!("homeassistant/{component}/{id}/{object}/config"),
            config.to_string(),
        );
    };
    let on_off = |on: bool| if on { "ON" } else { "OFF" }.to_string();
    let mut states = Vec::new();

    entity(
        "binary_sensor",
        "running",
        "",
        "Running",
        json!({
            "device_class": "running",
            "entity_category": "diagnostic",
            "state_topic": availability(id),
            "payload_on": "online",
            "payload_off": "offline",
        }),
    );
    entity(
        "button",
        "restart",
        "",
        "Restart",
        json!({
            "device_class": "restart",
            "entity_category": "config",
            "command_topic": format!("{base}/restart/set"),
            "payload_press": "PRESS",
        }),
    );
    entity(
        "sensor",
        "version",
        "",
        "Version",
        json!({
            "icon": "mdi:tag",
            "entity_category": "diagnostic",
            "state_topic": format!("{base}/version"),
        }),
    );
    states.push((format!("{base}/version"), version.to_string()));

    if let Some(update) = update {
        let mut config = json!({
            "title": "MultiSendSpin",
            "entity_category": "config",
            "state_topic": format!("{base}/update"),
            "json_attributes_topic": format!("{base}/update/attributes"),
        });
        if update.installable {
            config["command_topic"] = format!("{base}/update/set").into();
            config["payload_install"] = "INSTALL".into();
        }
        entity("update", "update", "", "Update", config);
        let mut state = json!({ "installed_version": version, "in_progress": update.in_progress });
        if let Some(latest) = &update.latest {
            state["latest_version"] = latest.version.as_str().into();
            state["release_url"] = latest.url.as_str().into();
        }
        states.push((format!("{base}/update"), state.to_string()));
        let message = json!({ "message": update.error });
        states.push((format!("{base}/update/attributes"), message.to_string()));
    }

    let mut fault = |object: &str, name: &str, message: Option<&str>| {
        entity(
            "binary_sensor",
            object,
            "",
            &format!("{name} problem"),
            json!({
                "device_class": "problem",
                "entity_category": "diagnostic",
                "state_topic": format!("{base}/{object}"),
                "json_attributes_topic": format!("{base}/{object}/attributes"),
            }),
        );
        states.push((format!("{base}/{object}"), on_off(message.is_some())));
        let message = json!({ "message": message }).to_string();
        states.push((format!("{base}/{object}/attributes"), message));
    };
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    for player in players {
        let usual = match player["state"].as_str() {
            Some("WaitingForDevice") => Some("The sound card is missing."),
            Some("WaitingForServer") => Some("Music Assistant was not found in the network."),
            Some("Reconnecting") => Some("Not connected to Music Assistant."),
            _ => None,
        };
        let message = usual.map(|usual| player["errorMessage"].as_str().unwrap_or(usual));
        // The client id stays the same when the player gets a new name.
        let object = format!("player_{}", slug(&text(&player["clientId"])));
        fault(&object, &text(&player["name"]), message);
    }
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let boards = list(&triggers["boards"]);
    for board in &boards {
        let name = board["displayName"].as_str().unwrap_or("Relay board");
        let error = board["errorMessage"].as_str();
        let message = match board["state"].as_str() {
            Some("Disabled") => None,
            Some("Connected") => error,
            _ => Some(error.unwrap_or("The relay board is not connected.")),
        };
        let object = format!("board_{}", slug(&text(&board["boardId"])));
        fault(&object, name, message);
    }
    for board in &boards {
        for relay in list(&board["triggers"]) {
            let object = relay_object(board, &relay["channel"]);
            let rooms: Vec<_> = list(&relay["customSinkDisplayNames"])
                .iter()
                .map(text)
                .collect();
            let name = if rooms.is_empty() {
                let board = board["displayName"].as_str().unwrap_or("Board");
                format!("{board} relay {}", relay["channel"])
            } else {
                format!("Amp {}", rooms.join(", "))
            };
            let topic = format!("{base}/{object}");
            let power = json!({ "device_class": "power", "state_topic": topic });
            entity("binary_sensor", &object, "", &name, power);
            entity(
                "switch",
                &object,
                "_override",
                &format!("{name} always on"),
                json!({
                    "icon": "mdi:hand-back-right",
                    "state_topic": format!("{topic}/override"),
                    "command_topic": format!("{topic}/set"),
                }),
            );
            let power = match relay["relayState"].as_str() {
                Some("On") => "ON",
                Some("Off") => "OFF",
                // Home Assistant shows "unknown" for this word.
                _ => "None",
            };
            let held = on_off(relay["isOverridden"] == true);
            states.push((format!("{topic}/override"), held));
            states.push((topic, power.into()));
        }
    }
    messages.extend(states);
    messages
}

#[derive(Debug, PartialEq)]
enum Reaction {
    Restart,
    Update,
    Hold {
        board: String,
        channel: u8,
        on: bool,
    },
    /// Left over from something that is gone, or a command that would run again after every start.
    Clear,
    Nothing,
}

/// What to do about a message from the broker. It also sends back everything the program says.
fn react(
    id: &str,
    triggers: &Value,
    sent: &Messages,
    topic: &str,
    payload: &[u8],
    retained: bool,
) -> Reaction {
    if retained {
        return match sent.contains_key(topic) {
            true => Reaction::Nothing,
            false => Reaction::Clear,
        };
    }
    let base = base(id);
    let Some(object) = topic
        .strip_prefix(&base)
        .and_then(|topic| topic.strip_prefix('/')?.strip_suffix("/set"))
    else {
        return Reaction::Nothing;
    };
    let on = match (object, payload) {
        ("restart", b"PRESS") => return Reaction::Restart,
        ("update", b"INSTALL") => return Reaction::Update,
        (_, b"ON") => true,
        (_, b"OFF") => false,
        _ => return Reaction::Nothing,
    };
    let boards = triggers["boards"].as_array().into_iter().flatten();
    let mut relays = boards.flat_map(|board| {
        let relays = board["triggers"].as_array().into_iter().flatten();
        relays.map(move |relay| (board, &relay["channel"]))
    });
    match relays.find(|(board, channel)| relay_object(board, channel) == object) {
        Some((board, channel)) => Reaction::Hold {
            board: board["boardId"].as_str().unwrap_or_default().into(),
            channel: channel.as_u64().unwrap_or_default() as u8,
            on,
        },
        None => Reaction::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const ID: &str = "multisendspin_1a2b3c4d";

    async fn frame(socket: &mut TcpStream) -> (u8, Vec<u8>) {
        let header = socket.read_u8().await.unwrap();
        let mut len = 0;
        for shift in [0, 7, 14, 21] {
            let byte = socket.read_u8().await.unwrap();
            len |= usize::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                break;
            }
        }
        let mut data = vec![0; len];
        socket.read_exact(&mut data).await.unwrap();
        (header, data)
    }

    async fn connect_and_subscribe(listener: &TcpListener) -> (TcpStream, [u8; 2]) {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert_eq!(frame(&mut socket).await.0, 0x10);
        socket.write_all(&[0x20, 2, 0, 0]).await.unwrap();
        let (header, request) = frame(&mut socket).await;
        assert_eq!(header, 0x82);
        let filters: Vec<_> = [
            format!("homeassistant/+/{ID}/+/config"),
            format!("{}/#", base(ID)),
        ]
        .into_iter()
        .flat_map(|filter| {
            (filter.len() as u16)
                .to_be_bytes()
                .into_iter()
                .chain(filter.into_bytes())
                .chain([1])
        })
        .collect();
        assert_eq!(&request[2..], filters);
        let packet_id = [request[0], request[1]];
        (socket, packet_id)
    }

    /// Everything is announced before "online".
    async fn until_online(socket: &mut TcpStream) {
        let mut discovered = false;
        loop {
            let (header, packet) = frame(socket).await;
            assert_eq!(header, 0x33);
            let len = usize::from(u16::from_be_bytes([packet[0], packet[1]]));
            let topic = std::str::from_utf8(&packet[2..2 + len]).unwrap();
            if topic == availability(ID) {
                assert!(discovered);
                assert_eq!(&packet[len + 4..], b"online");
                break;
            }
            discovered |= topic.starts_with("homeassistant/");
        }
    }

    #[tokio::test]
    async fn reconnect_waits_for_both_subscriptions_before_publishing_online() {
        let (dir, app) = crate::line_in::tests::mock_app();
        app.start().await;
        let broker = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let settings = Settings {
            host: "::ffff:127.0.0.1".into(),
            port: broker.local_addr().unwrap().port(),
            instance_id: "1a2b3c4d".into(),
            ..Settings::default()
        };
        let client_app = app.clone();
        let client =
            tokio::spawn(async move { client_app.mqtt.session(&client_app, &settings).await });
        tokio::time::timeout(Duration::from_secs(15), async {
            let (mut socket, [hi, lo]) = connect_and_subscribe(&broker).await;
            assert_eq!(app.mqtt.view()["connected"], false);
            socket.write_all(&[0x90, 4, hi, lo, 1, 0x80]).await.unwrap();
            // Home Assistant still sees everything, it only cannot switch anything.
            until_online(&mut socket).await;
            assert_eq!(app.mqtt.view()["connected"], true);
            assert!(app.mqtt.view()["errorMessage"]
                .as_str()
                .unwrap()
                .contains("rejected"));
            drop(socket);

            let (mut socket, [hi, lo]) = connect_and_subscribe(&broker).await;
            assert_eq!(app.mqtt.view()["connected"], false);
            assert!(
                tokio::time::timeout(Duration::from_millis(100), socket.read_u8())
                    .await
                    .is_err()
            );
            socket.write_all(&[0x90, 4, hi, lo, 1, 1]).await.unwrap();
            until_online(&mut socket).await;
            assert_eq!(app.mqtt.view()["connected"], true);
            assert!(app.mqtt.view()["errorMessage"].is_null());
        })
        .await
        .unwrap();
        client.abort();
        let _ = client.await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn triggers() -> Value {
        let relay = |channel, names: &[&str], state, held| json!({ "channel": channel, "customSinkDisplayNames": names, "relayState": state, "isOverridden": held });
        json!({ "enabled": true, "boards": [
            { "boardId": "FTDI:A1", "displayName": "Relais", "state": "Connected", "errorMessage": null, "triggers": [
                relay(1, &["Küche"], "On", true), relay(2, &["Bad", "WC"], "Off", false), relay(3, &[], "Off", false),
            ] },
            { "boardId": "GPIO:77", "displayName": "Pi", "state": "Error", "errorMessage": "No such chip", "triggers": [
                relay(1, &[], "Unknown", false),
            ] },
        ] })
    }

    fn player(name: &str, state: &str, error: Option<&str>) -> Value {
        json!({ "name": name, "clientId": format!("sendspin-{name}"), "state": state, "errorMessage": error })
    }

    fn all() -> Messages {
        let players = [
            player("bad", "Playing", None),
            player("kueche", "Reconnecting", Some("No answer")),
        ];
        messages(
            ID,
            "1.2.0",
            None,
            Some(&update::Status::default()),
            &players,
            &triggers(),
        )
    }

    /// The discovery message of an entity.
    fn config(messages: &Messages, component: &str, object: &str) -> Value {
        let topic = format!("homeassistant/{component}/{ID}/{object}/config");
        let known: Vec<_> = messages.keys().collect();
        serde_json::from_str(
            messages
                .get(&topic)
                .unwrap_or_else(|| panic!("{topic} not in {known:#?}")),
        )
        .unwrap()
    }

    fn state<'a>(messages: &'a Messages, component: &str, object: &str) -> &'a str {
        &messages[config(messages, component, object)["state_topic"]
            .as_str()
            .unwrap()]
    }

    fn attributes(messages: &Messages, component: &str, object: &str) -> Value {
        let topic = config(messages, component, object)["json_attributes_topic"]
            .as_str()
            .unwrap()
            .to_string();
        serde_json::from_str(&messages[&topic]).unwrap()
    }

    #[test]
    fn the_device_links_to_the_web_interface() {
        let link = |url| {
            let messages = messages(ID, "1.2.0", url, None, &[], &json!({ "boards": [] }));
            config(&messages, "button", "restart")["device"].clone()
        };
        let url = "http://192.0.2.7:8096";
        assert_eq!(link(Some(url))["configuration_url"], url);
        // Home Assistant refuses the whole message if there is no address in it.
        assert!(link(None).get("configuration_url").is_none());
    }

    #[test]
    fn remote_mqtt_always_uses_tls_even_on_the_plaintext_port() {
        for host in [
            "broker.example",
            "192.0.2.2",
            "::ffff:192.0.2.2",
            "::127.0.0.1",
        ] {
            let settings = Settings {
                host: host.into(),
                port: 1883,
                ..Settings::default()
            };
            assert!(matches!(
                broker_options(
                    "test",
                    &settings,
                    true,
                    rustls_native_certs::load_native_certs
                )
                .unwrap()
                .transport(),
                Transport::Tls(_)
            ));
        }
        for host in ["localhost", "127.0.0.1", "::1", "::ffff:127.0.0.1"] {
            let settings = Settings {
                host: host.into(),
                ..Settings::default()
            };
            let options = broker_options("test", &settings, true, || {
                panic!("loopback uses no CA roots")
            })
            .unwrap();
            assert!(matches!(options.transport(), Transport::Tcp));
            assert!(options
                .broker_address()
                .0
                .parse::<std::net::IpAddr>()
                .unwrap()
                .to_canonical()
                .is_loopback());
        }
    }

    #[test]
    fn remote_mqtt_runs_without_tls_only_when_it_is_switched_off() {
        let settings = Settings {
            host: "192.0.2.2".into(),
            ..Settings::default()
        };
        let options = broker_options("test", &settings, false, || {
            panic!("needs no certificates without TLS")
        });
        assert!(matches!(options.unwrap().transport(), Transport::Tcp));
    }

    #[test]
    fn remote_mqtt_reports_a_missing_or_unusable_trust_store() {
        let settings = Settings {
            host: "broker.example".into(),
            ..Settings::default()
        };
        for certs in [vec![], vec![vec![1, 2, 3].into()]] {
            let result = broker_options("test", &settings, true, || {
                let mut native = rustls_native_certs::CertificateResult::default();
                native.certs = certs;
                native
            });
            assert_eq!(result.err(), Some(NO_TRUSTED_CERTIFICATES));
        }
    }

    #[test]
    fn settings_are_checked_and_the_password_stays() {
        let dir = std::env::temp_dir().join(format!("mss-mqtt-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mqtt = Mqtt::new(&dir);
        let change = |enabled, host: &str, port, password: Option<&str>| {
            mqtt.change(Change {
                enabled,
                host: host.into(),
                port,
                username: "me".into(),
                password: password.map(String::from),
            })
        };
        change(true, " broker ", 1883, Some("secret")).unwrap();
        for (host, port) in [
            ("", 1883),
            ("mqtt://broker", 1883),
            ("me@broker", 1883),
            ("broker", 0),
            ("broker", 65536),
        ] {
            assert!(change(true, host, port, None).is_err(), "{host}:{port}");
        }
        change(true, "broker", 1883, None).unwrap();
        let saved = Mqtt::new(&dir).saved.read(Clone::clone);
        assert_eq!(
            (&*saved.host, saved.port, &*saved.password),
            ("broker", 1883, "secret")
        );
        let id = saved.instance_id;
        change(false, "", 1883, Some("")).unwrap();
        let saved = Mqtt::new(&dir).saved.read(Clone::clone);
        assert_eq!(
            (saved.enabled, &*saved.password, saved.instance_id),
            (false, "", id)
        );
        assert!(!mqtt.view().to_string().contains("secret"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_password_only_goes_to_the_broker_it_was_entered_for() {
        let dir = std::env::temp_dir().join(format!("mss-mqtt-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mqtt = Mqtt::new(&dir);
        let change = |enabled, host: &str, port, username: &str, password: Option<&str>| {
            mqtt.change(Change {
                enabled,
                host: host.into(),
                port,
                username: username.into(),
                password: password.map(String::from),
            })
        };
        let password = || mqtt.saved.read(|settings| settings.password.clone());
        change(true, "broker", 1883, "me", Some("secret")).unwrap();
        for (enabled, host, port) in [
            (true, "thief", 1883),
            (true, "broker", 1884),
            (false, "thief", 1883),
        ] {
            assert!(change(enabled, host, port, "me", None).is_err());
            assert_eq!(mqtt.view()["host"], "broker");
        }
        // Without a user name it is not sent now, but it could be later.
        change(true, "thief", 1883, "", None).unwrap();
        assert_eq!(password(), "");
        change(true, "other", 1884, "me", Some("new")).unwrap();
        assert_eq!(password(), "new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn home_assistant_finds_one_device_with_everything() {
        let messages = all();
        let configs: Vec<_> = messages
            .iter()
            .filter(|(topic, _)| topic.starts_with("homeassistant/"))
            .collect();
        // Running, restart, version, update, 4 relays with a switch each, 2 players, 2 boards
        assert_eq!(configs.len(), 4 + 2 * 4 + 2 + 2);
        let mut ids = std::collections::HashSet::new();
        for (topic, config) in configs {
            let config: Value = serde_json::from_str(config).unwrap();
            // Home Assistant refuses an entity with an empty setting.
            assert!(!config.to_string().contains("null"), "{topic}: {config}");
            assert_eq!(config["device"]["identifiers"], json!([ID]), "{topic}");
            assert!(
                ids.insert(config["unique_id"].as_str().unwrap().to_string()),
                "{topic}"
            );
            for key in ["state_topic", "json_attributes_topic", "availability_topic"] {
                if let Some(state) = config[key].as_str() {
                    assert!(messages.contains_key(state), "{topic} waits for {state}");
                }
            }
        }
        assert_eq!(state(&messages, "sensor", "version"), "1.2.0");
        assert_eq!(state(&messages, "binary_sensor", "running"), "online");
        // A stopped program is "not running", not "unavailable".
        assert!(config(&messages, "binary_sensor", "running")["availability_topic"].is_null());
        assert!(config(&messages, "button", "restart")["availability_topic"].is_string());
    }

    #[test]
    fn relays_are_called_like_the_rooms() {
        let messages = all();
        let relay = |channel: u8| format!("relay_FTDI_A1_{channel}");
        assert_eq!(
            config(&messages, "binary_sensor", &relay(1))["name"],
            "Amp Küche"
        );
        assert_eq!(
            config(&messages, "switch", &relay(1))["name"],
            "Amp Küche always on"
        );
        assert_eq!(
            config(&messages, "binary_sensor", &relay(2))["name"],
            "Amp Bad, WC"
        );
        assert_eq!(
            config(&messages, "binary_sensor", &relay(3))["name"],
            "Relais relay 3"
        );
        assert_eq!(state(&messages, "binary_sensor", &relay(1)), "ON");
        assert_eq!(state(&messages, "switch", &relay(1)), "ON");
        assert_eq!(state(&messages, "binary_sensor", &relay(2)), "OFF");
        assert_eq!(state(&messages, "switch", &relay(2)), "OFF");
        // This is how Home Assistant wants "unknown".
        assert_eq!(state(&messages, "binary_sensor", "relay_GPIO_77_1"), "None");
    }

    #[test]
    fn faults_say_what_is_missing() {
        let fault = |state_name: &str, error| {
            let messages = messages(
                ID,
                "1",
                None,
                None,
                &[player("bad", state_name, error)],
                &triggers(),
            );
            let object = "player_sendspin-bad";
            (
                state(&messages, "binary_sensor", object).to_string(),
                attributes(&messages, "binary_sensor", object)["message"].clone(),
            )
        };
        let on = |message: &str| ("ON".to_string(), json!(message));
        let off = || ("OFF".to_string(), Value::Null);
        assert_eq!(
            fault("WaitingForDevice", Some("Audio device disconnected.")),
            on("Audio device disconnected.")
        );
        assert_eq!(
            fault("WaitingForDevice", None),
            on("The sound card is missing.")
        );
        assert_eq!(
            fault(
                "Reconnecting",
                Some("Cannot connect to Music Assistant at x.")
            ),
            on("Cannot connect to Music Assistant at x.")
        );
        assert_eq!(
            fault("WaitingForServer", None),
            on("Music Assistant was not found in the network.")
        );
        for fine in ["Starting", "Connected", "Playing", "Stopped"] {
            assert_eq!(fault(fine, None), off(), "{fine}");
        }

        let messages = all();
        assert_eq!(state(&messages, "binary_sensor", "board_FTDI_A1"), "OFF");
        assert_eq!(state(&messages, "binary_sensor", "board_GPIO_77"), "ON");
        assert_eq!(
            attributes(&messages, "binary_sensor", "board_GPIO_77")["message"],
            "No such chip"
        );
        assert_eq!(
            config(&messages, "binary_sensor", "board_GPIO_77")["device_class"],
            "problem"
        );
    }

    #[test]
    fn a_connected_board_with_unconfirmed_readback_reports_a_fault() {
        let mut boards = triggers();
        boards["boards"][0]["errorMessage"] = json!("The relays may be wrong");
        boards["boards"][0]["triggers"][0]["relayState"] = json!("Unknown");
        let messages = messages(ID, "1", None, None, &[], &boards);
        assert_eq!(state(&messages, "binary_sensor", "board_FTDI_A1"), "ON");
        assert_eq!(state(&messages, "binary_sensor", "relay_FTDI_A1_1"), "None");
    }

    #[test]
    fn an_update_can_only_be_installed_where_that_works() {
        let mut status = update::Status::default();
        let of = |status: Option<&update::Status>| {
            messages(ID, "1.2.0", None, status, &[], &json!({ "boards": [] }))
        };
        let messages = of(Some(&status));
        assert!(config(&messages, "update", "update")["command_topic"].is_null());
        assert_eq!(
            state(&messages, "update", "update"),
            json!({ "installed_version": "1.2.0", "in_progress": false }).to_string()
        );

        status.installable = true;
        status.in_progress = true;
        status.latest = Some(update::Release {
            version: "1.3.0".into(),
            url: "https://example.org/1.3.0".into(),
        });
        status.error = Some("Update to 1.3.0 failed".into());
        let messages = of(Some(&status));
        assert_eq!(
            config(&messages, "update", "update")["payload_install"],
            "INSTALL"
        );
        let state: Value = serde_json::from_str(state(&messages, "update", "update")).unwrap();
        assert_eq!(
            state,
            json!({ "installed_version": "1.2.0", "latest_version": "1.3.0", "release_url": "https://example.org/1.3.0", "in_progress": true })
        );
        assert_eq!(
            attributes(&messages, "update", "update")["message"],
            "Update to 1.3.0 failed"
        );

        assert!(
            !of(None).keys().any(|topic| topic.contains("update")),
            "the add-on is updated by Home Assistant itself"
        );
    }

    #[test]
    fn commands_do_what_their_entity_says() {
        let messages = messages(
            ID,
            "1",
            None,
            Some(&update::Status {
                installable: true,
                ..Default::default()
            }),
            &[],
            &triggers(),
        );
        let command = |component: &str, object: &str, payload: &str| {
            let config = config(&messages, component, object);
            react(
                ID,
                &triggers(),
                &messages,
                config["command_topic"].as_str().unwrap(),
                payload.as_bytes(),
                false,
            )
        };
        assert_eq!(command("button", "restart", "PRESS"), Reaction::Restart);
        assert_eq!(command("update", "update", "INSTALL"), Reaction::Update);
        let hold = |board: &str, channel, on| Reaction::Hold {
            board: board.into(),
            channel,
            on,
        };
        assert_eq!(
            command("switch", "relay_FTDI_A1_2", "ON"),
            hold("FTDI:A1", 2, true)
        );
        assert_eq!(
            command("switch", "relay_GPIO_77_1", "OFF"),
            hold("GPIO:77", 1, false)
        );
        assert_eq!(
            command("switch", "relay_FTDI_A1_2", "maybe"),
            Reaction::Nothing
        );
        assert_eq!(command("button", "restart", ""), Reaction::Nothing);
    }

    // One worker, because it starts the newest task first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn the_last_relay_command_counts() {
        let (dir, app) = crate::line_in::tests::mock_app();
        app.triggers.set_enabled(true).await.unwrap();
        let (id, kind) = ("MOCK001".to_string(), crate::config::BoardType::Ftdi);
        app.triggers
            .add(Some(id), None, kind, 8, false, None)
            .await
            .unwrap();
        for commands in [[true, false], [false, true]] {
            let commanded = app.clone();
            tokio::spawn(async move {
                for on in commands {
                    let (board, channel) = ("MOCK001".into(), 1);
                    obey(&commanded, Reaction::Hold { board, channel, on });
                }
            })
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            let status = app.triggers.status(|_| String::new());
            let relay = &status["boards"][0]["triggers"][0];
            assert_eq!(relay["isOverridden"], commands[1], "{commands:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_kept_command_never_runs_and_leftovers_go() {
        let messages = all();
        let see = |topic: &str, payload: &str, retained| {
            react(
                ID,
                &triggers(),
                &messages,
                topic,
                payload.as_bytes(),
                retained,
            )
        };
        let restart = config(&messages, "button", "restart")["command_topic"]
            .as_str()
            .unwrap()
            .to_string();
        // It would restart the program again and again.
        assert_eq!(see(&restart, "PRESS", true), Reaction::Clear);
        let gone = format!("homeassistant/binary_sensor/{ID}/player_sendspin-gone/config");
        assert_eq!(see(&gone, "{}", true), Reaction::Clear);
        assert_eq!(
            see(&gone, "", false),
            Reaction::Nothing,
            "the answer to clearing it"
        );
        let known = messages.keys().next().unwrap();
        assert_eq!(see(known, "{}", true), Reaction::Nothing);
        assert_eq!(see(known, "{}", false), Reaction::Nothing);
    }
}
