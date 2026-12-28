//! What all parts of the program share.

use std::sync::Arc;

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::audio::pactl;
use crate::cards::Cards;
use crate::config::{
    self, Devices as SavedDevices, Onboarding, Players as SavedPlayers, Settings, YamlFile,
};
use crate::devices::{self, Devices};
use crate::discovery::Discovery;
use crate::env::Env;
use crate::line_in::LineIns;
use crate::logs::Logs;
use crate::mqtt::Mqtt;
use crate::player::Players;
use crate::signalr::{self, Hub};
use crate::sinks::Sinks;
use crate::triggers::Triggers;
use crate::update::{self, Updates};

pub struct App {
    pub env: Env,
    pub logs: Arc<Logs>,
    /// Messages for the main page of the web UI.
    pub status: Hub,
    pub saved_players: YamlFile<SavedPlayers>,
    pub saved_devices: YamlFile<SavedDevices>,
    pub settings: YamlFile<Settings>,
    pub onboarding: YamlFile<Onboarding>,
    pub devices: Devices,
    pub cards: Cards,
    pub sinks: Sinks,
    pub players: Players,
    pub discovery: Discovery,
    pub triggers: Arc<Triggers>,
    pub line_ins: LineIns,
    pub mqtt: Mqtt,
    pub updates: Updates,
    /// Somebody wants the container to start again.
    pub restart: Notify,
    pub test_tone: tokio::sync::Mutex<()>,
    startup: Mutex<Vec<Phase>>,
}

#[derive(Clone, Serialize)]
struct Phase {
    id: &'static str,
    name: &'static str,
    status: &'static str,
    detail: Option<String>,
}

impl App {
    pub fn new(env: Env, logs: Arc<Logs>) -> Self {
        let dir = env.config_dir.clone();
        if let Err(error) = std::fs::create_dir_all(&dir) {
            tracing::error!("{} cannot be created: {error}", dir.display());
        }
        let saved_players = YamlFile::<SavedPlayers>::load_private(&dir, "players.yaml");
        if saved_players.read(|players| config::normalize(&mut players.clone())) {
            if let Err(error) = saved_players.update(config::normalize) {
                tracing::error!("{error}");
            }
        }
        let phase = |id, name| Phase {
            id,
            name,
            status: "Pending",
            detail: None,
        };
        Self {
            saved_players,
            saved_devices: YamlFile::load(&dir, "devices.yaml"),
            settings: YamlFile::load(&dir, "settings.yaml"),
            onboarding: YamlFile::load(&dir, "onboarding.yaml"),
            cards: Cards::new(&dir),
            sinks: Sinks::new(&dir),
            line_ins: LineIns::new(&dir),
            mqtt: Mqtt::new(&dir),
            updates: Updates::new(&env),
            restart: Notify::new(),
            triggers: Arc::new(Triggers::new(&dir, env.mock)),
            env,
            logs,
            status: Hub::default(),
            devices: Devices::default(),
            players: Players::default(),
            discovery: Discovery::default(),
            test_tone: Default::default(),
            startup: Mutex::new(vec![
                phase("devices", "Detecting audio devices"),
                phase("sinkreset", "Resetting audio sinks"),
                phase("players", "Starting audio players"),
            ]),
        }
    }

    /// Runs after the web server is up. A failed phase never stops the next one.
    pub async fn start(self: &Arc<Self>) {
        self.set_phase("devices", "InProgress", None);
        match devices::refresh(self).await {
            Ok(_) => self.set_phase("devices", "Completed", None),
            Err(error) => {
                tracing::error!("{error}");
                self.set_phase("devices", "Failed", Some(error.message));
            }
        }
        self.set_phase("sinkreset", "InProgress", None);
        let reset = if self.env.reset_sinks && !self.env.mock {
            pactl::cycle_outputs().await
        } else {
            Ok(())
        };
        match reset {
            Ok(()) => self.set_phase("sinkreset", "Completed", None),
            Err(error) => {
                tracing::warn!("{error}");
                self.set_phase("sinkreset", "Failed", Some(error));
            }
        }
        self.set_phase("players", "InProgress", None);
        self.players.autostart(self).await;
        self.line_ins.start(self).await;
        self.set_phase("players", "Completed", None);
        tracing::info!("Startup complete");
    }

    fn set_phase(&self, id: &str, status: &'static str, detail: Option<String>) {
        if let Some(phase) = self.startup.lock().iter_mut().find(|phase| phase.id == id) {
            phase.status = status;
            phase.detail = detail;
        }
        self.status.send("StartupProgress", &[self.startup()]);
    }

    pub fn startup(&self) -> Value {
        let phases = self.startup.lock().clone();
        let complete = phases
            .iter()
            .all(|phase| matches!(phase.status, "Completed" | "Failed"));
        json!({ "complete": complete, "phases": phases })
    }

    /// The start is over and PulseAudio answers, with or without sound cards. An update is taken
    /// back if this does not come true. Home Assistant looks after its PulseAudio itself.
    pub fn healthy(&self) -> bool {
        self.env.haos
            || self.startup.lock().iter().all(|phase| match phase.status {
                "Completed" => true,
                "Failed" => phase.id != "devices",
                _ => false,
            })
    }

    /// Docker starts a container again that ended by itself, Home Assistant wants to be asked.
    pub async fn restart(&self) {
        if !self.env.haos {
            self.restart.notify_one();
            return;
        }
        // Like in the entrypoint: the socket comes first and needs no token.
        let socket = std::env::var("SUPERVISOR_SOCKET").unwrap_or_default();
        let token = std::env::var("SUPERVISOR_TOKEN").unwrap_or_default();
        let header = format!("Authorization: Bearer {token}");
        let way = match &*socket {
            "" => ["-H", &header],
            socket => ["--unix-socket", socket],
        };
        let mut arguments = vec!["-f", "-m", "60", "-X", "POST"];
        arguments.extend(way);
        arguments.push("http://supervisor/addons/self/restart");
        if let Err(error) = update::curl(&arguments, None).await {
            tracing::error!("Home Assistant did not restart the add-on: {error}");
        }
    }

    /// What a browser gets right after it connects.
    pub fn greeting(&self) -> Vec<String> {
        vec![
            signalr::invocation("StartupProgress", &[self.startup()]),
            signalr::invocation(
                "PlayerStatusUpdate",
                &[json!({ "players": self.players.views(self) })],
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn only_healthy_after_a_start_with_sound() {
        let (dir, app) = crate::line_in::tests::mock_app();
        assert!(!app.healthy(), "not started yet");
        app.start().await;
        assert!(app.healthy());
        app.set_phase("sinkreset", "Failed", None);
        assert!(app.healthy(), "that is only a workaround for some cards");
        app.set_phase("devices", "Failed", None);
        assert!(!app.healthy(), "PulseAudio does not answer");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
