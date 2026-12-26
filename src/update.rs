//! Looks for a new version and replaces this Docker container, when Home Assistant asks for it.
//!
//! A container cannot replace itself: it would be gone in the middle. So it downloads the new image
//! and starts a helper container from its own, proven image. The helper stops the old container,
//! starts the new one and brings the old one back if the new one does not work. It removes itself
//! at the very end. Until then Docker starts it again, for example after a power failure.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::config::YamlFile;
use crate::env::Env;

const SOCKET: &str = "/var/run/docker.sock";
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
/// Keeps the image of the running version. Docker may delete it as soon as "latest" is a newer one.
const PREVIOUS: &str = "multisendspin:previous";
/// The next version waits for a helper with this name, too.
const HELPER: &str = "multisendspin-update";
/// What Docker says about a container that does not exist.
const NOT_THERE: &str = "No such container";
/// Seconds that a new version has to get healthy.
const PROOF: u64 = 180;

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Default)]
pub struct Status {
    pub latest: Option<Release>,
    /// Docker can be reached and the container can be replaced.
    pub installable: bool,
    pub in_progress: bool,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct Release {
    pub version: String,
    pub url: String,
}

/// What the helper, the old and the new version tell each other, in update.yaml.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Attempt {
    version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// None where Home Assistant updates the program itself.
pub struct Updates(Option<Mutex<Status>>);

impl Updates {
    pub fn new(env: &Env) -> Self {
        Self((!env.haos).then(Default::default))
    }

    pub fn status(&self) -> Option<Status> {
        self.0.as_ref().map(|status| status.lock().clone())
    }

    fn change(&self, change: impl FnOnce(&mut Status)) {
        if let Some(status) = &self.0 {
            change(&mut status.lock());
        }
    }

    /// Never ends.
    pub async fn watch(&self, env: &Env) {
        if self.0.is_none() {
            return std::future::pending().await;
        }
        loop {
            self.finish(env).await;
            let installable = match replaceable().await {
                Ok(_) => true,
                Err(error) => {
                    tracing::info!(
                        "Home Assistant can show updates, but not install them: {error}"
                    );
                    false
                }
            };
            self.change(|status| status.installable = installable);
            match latest().await {
                Ok(release) => self.change(|status| status.latest = Some(release)),
                Err(error) => tracing::info!("Looking for a new version failed: {error}"),
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    }

    /// Looks at how the last update went.
    async fn finish(&self, env: &Env) {
        if attempt(&env.config_dir).read(|last| last.version.is_empty()) {
            return;
        }
        // While the helper is there, it is at work. Only a power failure keeps it from starting.
        // Any other error may pass, and without Docker nobody can tell.
        let helper = format!("/containers/{HELPER}/start");
        let mut known = String::new();
        while Path::new(SOCKET).exists() {
            match docker("POST", &helper, None).await {
                Err(error) if error.contains(NOT_THERE) => break,
                Err(error) if error != known => {
                    tracing::info!("Waiting for the end of the update: {error}");
                    known = error;
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let file = attempt(&env.config_dir);
        let last = file.read(Clone::clone);
        // Somebody may have installed an even newer one by hand since then.
        if last.error.is_none() && !newer(&last.version, &env.version) {
            tracing::info!("Updated to {}", env.version);
            if let Err(error) = docker("DELETE", &format!("/images/{PREVIOUS}"), None).await {
                tracing::info!("The image of the old version stays: {error}");
            }
        } else {
            let error = last.error.unwrap_or("It did not finish.".into());
            self.failed(&last.version, &error).await;
        }
        let _ = file.update(|attempt| *attempt = Attempt::default());
    }

    async fn failed(&self, version: &str, error: &str) {
        // Otherwise the next "docker compose up" starts the version that does not work.
        if let Ok(container) = replaceable().await {
            if let Err(error) = tag(&container, &image()).await {
                tracing::warn!(
                    "The image of the running version did not get its name back: {error}"
                );
            }
        }
        let error = format!("Update to {version} failed, still running the old version. {error}");
        tracing::error!("{error}");
        self.change(|status| {
            status.error = Some(error);
            status.in_progress = false;
        });
    }

    pub async fn install(&self, env: &Env) {
        let mut wanted = None;
        self.change(|status| {
            wanted = status
                .latest
                .clone()
                .filter(|latest| newer(&latest.version, &env.version))
                .filter(|_| status.installable && !status.in_progress);
            if wanted.is_some() {
                status.in_progress = true;
                status.error = None;
            }
        });
        let Some(Release { version, .. }) = wanted else {
            tracing::warn!("Home Assistant asks for an update, but there is nothing to install");
            return;
        };
        tracing::info!("Home Assistant asks for the update to {version}");
        match start_helper(env, &version).await {
            // It only returns if the update failed. Otherwise this container is stopped meanwhile.
            Ok(()) => self.finish(env).await,
            Err(error) => {
                let _ = attempt(&env.config_dir).update(|attempt| *attempt = Attempt::default());
                self.failed(&version, &error).await;
            }
        }
    }
}

fn attempt(dir: &Path) -> YamlFile<Attempt> {
    YamlFile::load(dir, "update.yaml")
}

fn image() -> String {
    // Only tests set it.
    std::env::var("UPDATE_IMAGE").unwrap_or("ghcr.io/rtreichl/multisendspin:latest".into())
}

/// The image without its tag, and the tag.
fn split(image: &str) -> (&str, &str) {
    image.rsplit_once(':').unwrap_or((image, "latest"))
}

async fn latest() -> Result<Release> {
    let url = std::env::var("UPDATE_URL")
        .unwrap_or("https://api.github.com/repos/rtreichl/MultiSendSpin/releases/latest".into());
    let answer = curl(&["-f", "-L", "-m", "30", "-A", "multisendspin", &url], None).await?;
    let release: Value = serde_json::from_str(&answer).map_err(|error| error.to_string())?;
    let text = |key: &str| release[key].as_str().unwrap_or_default();
    let version = text("tag_name").trim_start_matches('v');
    if numbers(version).is_none() {
        return Err(format!("'{version}' is not a version"));
    }
    Ok(Release {
        version: version.into(),
        url: text("html_url").into(),
    })
}

fn numbers(version: &str) -> Option<Vec<u32>> {
    let numbers: Option<Vec<_>> = version.split('.').map(|part| part.parse().ok()).collect();
    numbers.filter(|numbers| numbers.len() == 3)
}

fn newer(version: &str, than: &str) -> bool {
    matches!((numbers(version), numbers(than)), (Some(version), Some(than)) if version > than)
}

/// This container, if it is one that can be replaced without asking further questions.
async fn replaceable() -> Result<Value> {
    if !Path::new(SOCKET).exists() {
        return Err(format!("{SOCKET} is not mounted into the container."));
    }
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let id = own_container(&mounts).ok_or("This is not a Docker container.")?;
    let container = docker("GET", &format!("/containers/{id}/json"), None).await?;
    let image = image();
    if container["Config"]["Image"] != *image {
        return Err(format!("The container was not started from {image}."));
    }
    if container["HostConfig"]["NetworkMode"] != "host" {
        return Err("The container does not use the network of the host.".into());
    }
    Ok(container)
}

/// Docker mounts some files from a folder that is called like the container.
fn own_container(mountinfo: &str) -> Option<&str> {
    let folders = mountinfo.split("/containers/").skip(1);
    folders
        .filter_map(|rest| rest.split('/').next())
        .find(|id| id.len() == 64 && id.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Gives the image of the container another name.
async fn tag(container: &Value, image: &str) -> Result<Value> {
    let id = container["Image"].as_str().unwrap_or_default();
    let (name, tag) = split(image);
    let path = format!("/images/{id}/tag?repo={name}&tag={tag}");
    docker("POST", &path, None).await
}

/// Downloads the new image and starts the helper from the old one.
async fn start_helper(env: &Env, version: &str) -> Result<()> {
    let container = replaceable().await?;
    let id = container["Id"].as_str().unwrap_or_default();
    tag(&container, PREVIOUS).await.map_err(|error| {
        format!("The image of this container is gone, please run \"docker compose up -d\". {error}")
    })?;
    let image = image();
    let (name, tag) = split(&image);
    let pull = format!("/images/create?fromImage={name}&tag={tag}");
    let (_, answer) = request("POST", &pull, None, 1800).await?;
    if let Some(error) = pull_error(&answer) {
        return Err(format!("The download failed: {error}"));
    }
    let new = docker("GET", &format!("/images/{image}/json"), None).await?;
    let label = &new["Config"]["Labels"]["org.opencontainers.image.version"];
    if label != version {
        let label = label.as_str().unwrap_or("unknown");
        return Err(format!("The published image is still version {label}."));
    }
    attempt(&env.config_dir)
        .update(|attempt| {
            *attempt = Attempt {
                version: version.into(),
                error: None,
            }
        })
        .map_err(|error| error.message)?;
    let helper = json!({
        "Image": PREVIOUS,
        "Entrypoint": ["multisendspin", "replace", id, image, env.config_dir],
        "Healthcheck": { "Test": ["NONE"] },
        "HostConfig": {
            "VolumesFrom": [id],
            "NetworkMode": "none",
            "RestartPolicy": { "Name": "unless-stopped" },
        },
    });
    // One that could not start any more would be in the way for ever.
    let _ = remove(HELPER).await;
    let create = format!("/containers/create?name={HELPER}");
    docker("POST", &create, Some(&helper)).await?;
    docker("POST", &format!("/containers/{HELPER}/start"), None).await?;
    Ok(())
}

/// Runs in the helper container, and again from the beginning if it was interrupted. So every step
/// also has to work if it was already done.
pub async fn replace(old: &str, image: &str, dir: &Path) {
    if let Err(error) = swap(old, image, dir).await {
        eprintln!("{error}");
        // Docker starts it again after a moment.
        std::process::exit(1);
    }
    let _ = remove(HELPER).await;
}

/// After an error, neither version is sure to run and it has to be called again.
async fn swap(old: &str, image: &str, dir: &Path) -> Result<()> {
    let Some(container) = find(old).await? else {
        return Ok(()); // It is only removed after the new version has proved itself.
    };
    // With a part of its id, because one from an interrupted update may still be there.
    let suffix = format!("-old-{old:.12}");
    let current = container["Name"].as_str().unwrap_or_default();
    let current = current.trim_start_matches('/');
    let name = current.strip_suffix(&suffix).unwrap_or(current);
    let aside = format!("{name}{suffix}");
    // With an error, it was already on the way back.
    if attempt(dir).read(|attempt| attempt.error.is_none()) {
        let error = match prove(&container, name, &aside, image).await {
            Ok(()) => {
                if let Err(error) = remove(old).await {
                    eprintln!("{error}");
                }
                return Ok(());
            }
            Err(error) => error,
        };
        // If Docker itself is gone, the computer is probably shutting down. That proves nothing.
        docker("GET", "/_ping", None).await?;
        eprintln!("{error}");
        // Before the old version starts, because it reads this.
        let _ = attempt(dir).update(|attempt| attempt.error = Some(error));
    }
    if let Some(new) = find(name).await?.filter(|found| found["Id"] != *old) {
        remove(new["Id"].as_str().unwrap_or_default()).await?;
    }
    if find(&aside).await?.is_some() {
        rename(old, name).await?;
    }
    docker("POST", &format!("/containers/{old}/start"), None).await?;
    Ok(())
}

/// Replaces the old container with a new one and waits until that works.
async fn prove(container: &Value, name: &str, aside: &str, image: &str) -> Result<()> {
    let old = container["Id"].as_str().unwrap_or_default();
    let new = match find(name).await?.filter(|found| found["Id"] != *old) {
        Some(new) => new,
        None => {
            let old_image = container["Image"].as_str().unwrap_or_default();
            let old_image = docker("GET", &format!("/images/{old_image}/json"), None).await?;
            let next = successor(container, &old_image, image);
            if find(aside).await?.is_none() {
                rename(old, aside).await?;
            }
            // The old one still runs, so nothing is lost if Docker does not like the new one.
            let create = format!("/containers/create?name={name}");
            docker("POST", &create, Some(&next)).await?
        }
    };
    let new = new["Id"].as_str().unwrap_or_default();
    docker("POST", &format!("/containers/{old}/stop"), None).await?;
    docker("POST", &format!("/containers/{new}/start"), None).await?;
    for waited in (0..).step_by(2) {
        let container = docker("GET", &format!("/containers/{new}/json"), None).await?;
        if let Some(result) = health(&container, waited) {
            return result;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    unreachable!("health() answers after a while");
}

async fn find(container: &str) -> Result<Option<Value>> {
    match docker("GET", &format!("/containers/{container}/json"), None).await {
        Err(error) if error.contains(NOT_THERE) => Ok(None),
        found => found.map(Some),
    }
}

async fn rename(container: &str, name: &str) -> Result<Value> {
    let path = format!("/containers/{container}/rename?name={name}");
    docker("POST", &path, None).await
}

async fn remove(container: &str) -> Result<Value> {
    docker(
        "DELETE",
        &format!("/containers/{container}?force=true"),
        None,
    )
    .await
}

/// The settings for the new container: what the user chose, without what came from the old image.
fn successor(container: &Value, old_image: &Value, image: &str) -> Value {
    let inherited = &old_image["Config"];
    let mut next = container["Config"].clone();
    if let (Some(all), Some(old)) = (next["Env"].as_array_mut(), inherited["Env"].as_array()) {
        all.retain(|entry| !old.contains(entry));
    }
    if let Some(labels) = next["Labels"].as_object_mut() {
        labels.retain(|key, value| inherited["Labels"][key] != *value);
    }
    if let Some(settings) = next.as_object_mut() {
        settings.retain(|key, value| inherited.get(key) != Some(value));
        // These come from the network of the host.
        settings.remove("Hostname");
        settings.remove("Domainname");
        settings.insert("Image".into(), image.into());
        settings.insert("HostConfig".into(), container["HostConfig"].clone());
    }
    next
}

/// Whether the new container works, or None if that is not clear yet after some seconds.
fn health(container: &Value, waited: u64) -> Option<Result<()>> {
    let state = &container["State"];
    let status = state["Status"].as_str().unwrap_or_default();
    if status != "running" || container["RestartCount"].as_u64() > Some(0) {
        return Some(Err(format!(
            "The new version does not start (exit code {}).",
            state["ExitCode"]
        )));
    }
    match state["Health"]["Status"].as_str() {
        Some("healthy") => Some(Ok(())),
        Some("unhealthy") => Some(Err("The new version does not work.".into())),
        // Without a health check it only has to keep running.
        None if waited >= 30 => Some(Ok(())),
        _ if waited >= PROOF => Some(Err("The new version did not get ready in time.".into())),
        _ => None,
    }
}

/// Docker already answers "OK" when a download starts, and reports the end line by line.
fn pull_error(answer: &str) -> Option<String> {
    let mut lines = answer
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok());
    lines.find_map(|line| Some(line["error"].as_str()?.into()))
}

async fn docker(method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
    let (ok, answer) = request(method, path, body, 120).await?;
    let answer: Value = serde_json::from_str(&answer).unwrap_or_default();
    if ok {
        Ok(answer)
    } else {
        let message = answer["message"].as_str().unwrap_or("unknown error");
        Err(format!("Docker: {message}"))
    }
}

async fn request(
    method: &str,
    path: &str,
    body: Option<&Value>,
    seconds: u32,
) -> Result<(bool, String)> {
    let url = format!("http://docker{path}");
    let seconds = seconds.to_string();
    let mut arguments = vec!["--unix-socket", SOCKET, "-X", method, "-m", &seconds];
    arguments.extend(["-H", "Content-Type: application/json"]);
    arguments.extend(["-w", "\n%{http_code}", "--data-binary", "@-", &url]);
    let answer = curl(&arguments, body).await?;
    let (answer, code) = answer.rsplit_once('\n').unwrap_or_default();
    Ok((code.starts_with('2') || code == "304", answer.into()))
}

/// curl is in the image anyway, and speaks both HTTPS and to Docker.
pub async fn curl(arguments: &[&str], body: Option<&Value>) -> Result<String> {
    let mut child = tokio::process::Command::new("curl")
        .args(["-sS"])
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("curl: {error}"))?;
    let body = body.map(Value::to_string).unwrap_or_default();
    if let Some(mut input) = child.stdin.take() {
        // curl may be gone already, then its message below says why.
        let _ = input.write_all(body.as_bytes()).await;
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_higher_version_is_new() {
        for (version, than) in [
            ("0.2.0", "0.1.9"),
            ("0.10.0", "0.9.0"),
            ("1.0.0", "0.9.9"),
            ("1.0.1", "1.0.0"),
        ] {
            assert!(newer(version, than), "{version} > {than}");
            assert!(!newer(than, version), "{than} < {version}");
        }
        for version in ["1.0.0", "nonsense", ""] {
            assert!(!newer(version, "1.0.0"), "{version}");
        }
    }

    #[test]
    fn finds_its_own_container_without_a_host_name_of_its_own() {
        let id = "0123456789abcdef".repeat(4);
        let line = |folder: &str| {
            format!("612 590 8:1 /var/lib/{folder}/containers/{id}/hostname /etc/hostname rw - ext4 /dev/sda1 rw\n")
        };
        assert_eq!(
            own_container(&format!("1 2 0:3 / / rw - overlay\n{}", line("docker"))),
            Some(&*id)
        );
        // The user's own folder may be called like that, too.
        let own = "9 2 8:1 /home/pi/containers/mss/mss-config /app/config rw - ext4 /dev/sda1 rw\n";
        assert_eq!(
            own_container(&format!("{own}{}", line("docker"))),
            Some(&*id)
        );
        for elsewhere in ["1 2 0:3 / / rw - overlay\n", own] {
            assert_eq!(own_container(elsewhere), None);
        }
    }

    #[test]
    fn a_failed_download_is_noticed() {
        // Docker answers 200 before it knows.
        let failed = "{\"status\":\"Pulling from x\"}\r\n{\"errorDetail\":{\"message\":\"no space left\"},\"error\":\"no space left\"}\r\n";
        assert_eq!(pull_error(failed), Some("no space left".into()));
        assert_eq!(pull_error("{\"status\":\"Pulling from x\"}\r\n{\"status\":\"Status: Downloaded newer image\"}\r\n"), None);
    }

    #[test]
    fn the_new_container_keeps_the_settings_but_not_the_old_version() {
        let old_image = json!({ "Config": {
            "Env": ["PATH=/bin", "APP_VERSION=0.1.0"],
            "Labels": { "org.opencontainers.image.version": "0.1.0", "same": "x" },
            "Entrypoint": ["/old.sh"], "Cmd": null, "WorkingDir": "/app", "ExposedPorts": { "8096/tcp": {} },
            "Healthcheck": { "Test": ["CMD-SHELL", "old"] },
        } });
        let container = json!({
            "Name": "/multisendspin",
            "Image": "sha256:old",
            "Config": {
                "Hostname": "raspberrypi", "Domainname": "", "Image": "ghcr.io/x/multisendspin:latest", "StopTimeout": 20,
                "Env": ["LOG_LEVEL=debug", "PATH=/bin", "APP_VERSION=0.1.0"],
                "Labels": { "org.opencontainers.image.version": "0.1.0", "same": "x",
                    "com.docker.compose.project": "mss" },
                "Entrypoint": ["/old.sh"], "Cmd": null, "WorkingDir": "/app", "ExposedPorts": { "8096/tcp": {} },
                "Healthcheck": { "Test": ["CMD-SHELL", "old"] },
            },
            "HostConfig": { "NetworkMode": "host", "Binds": ["/a:/app/config:rw"], "RestartPolicy": { "Name": "unless-stopped" } },
        });
        assert_eq!(
            successor(&container, &old_image, "ghcr.io/x/multisendspin:latest"),
            json!({
                "Image": "ghcr.io/x/multisendspin:latest", "StopTimeout": 20,
                "Env": ["LOG_LEVEL=debug"],
                "Labels": { "com.docker.compose.project": "mss" },
                "HostConfig": { "NetworkMode": "host", "Binds": ["/a:/app/config:rw"], "RestartPolicy": { "Name": "unless-stopped" } },
            })
        );

        // An own command survives.
        let mut own = container.clone();
        own["Config"]["Healthcheck"] = json!({ "Test": ["NONE"] });
        let next = successor(&own, &old_image, "x:latest");
        assert_eq!(next["Healthcheck"], json!({ "Test": ["NONE"] }));
    }

    #[test]
    fn a_new_version_has_to_prove_itself() {
        let container = |status: &str, health: Option<&str>, restarts: u32| {
            let mut state = json!({ "Status": status, "ExitCode": 1 });
            if let Some(health) = health {
                state["Health"] = json!({ "Status": health });
            }
            json!({ "State": state, "RestartCount": restarts })
        };
        assert_eq!(health(&container("running", Some("starting"), 0), 10), None);
        assert_eq!(
            health(&container("running", Some("healthy"), 0), 10),
            Some(Ok(()))
        );
        for broken in [
            health(&container("running", Some("unhealthy"), 0), 10),
            health(&container("restarting", Some("starting"), 1), 10),
            health(&container("running", Some("starting"), 1), 10),
            health(&container("exited", Some("starting"), 0), 10),
            health(&container("running", Some("starting"), 0), 180),
        ] {
            assert!(matches!(broken, Some(Err(_))), "{broken:?}");
        }
        // The user switched the health check off: it only has to keep running.
        assert_eq!(health(&container("running", None, 0), 10), None);
        assert_eq!(health(&container("running", None, 0), 30), Some(Ok(())));
    }
}
