use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use sendspin::audio::ControlUpdate;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{in_range, success, Body, Shared};
use crate::app::App;
use crate::audio::formats;
use crate::config::PlayerConfig;
use crate::discovery::server_url;
use crate::error::{Error, Result};
use crate::player::NewPlayer;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/players", get(list).post(create))
        .route("/players/formats", get(format_list))
        .route("/players/{name}", get(one).put(change).delete(delete))
        .route("/players/{name}/stats", get(stats))
        .route("/players/{name}/start", post(start))
        .route("/players/{name}/stop", post(stop))
        .route("/players/{name}/restart", post(restart))
        .route("/players/{name}/volume", put(volume))
        .route("/players/{name}/startup-volume", put(startup_volume))
        .route("/players/{name}/mute", put(mute))
        .route("/players/{name}/offset", put(offset))
        .route("/players/{name}/auto-resume", put(auto_resume))
        .route("/onboarding/create-players", post(create_many))
}

async fn list(State(app): Shared) -> Json<Value> {
    let players = app.players.views(&app);
    Json(json!({ "count": players.len(), "players": players }))
}

#[derive(Deserialize)]
struct FormatQuery {
    device: Option<String>,
}

async fn format_list(State(app): Shared, Query(query): Query<FormatQuery>) -> Json<Value> {
    let device = app
        .devices
        .for_player(query.device.as_deref().unwrap_or_default());
    Json(formats::options(
        device.and_then(|device| device.capabilities).as_ref(),
    ))
}

async fn one(State(app): Shared, Path(name): Path<String>) -> Result<Json<Value>> {
    Ok(Json(app.players.view(&app, &name)?))
}

async fn stats(State(app): Shared, Path(name): Path<String>) -> Result<Json<Value>> {
    Ok(Json(app.players.stats(&app, &name)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    name: String,
    device: Option<String>,
    server_url: Option<String>,
    volume: Option<i32>,
    delay_ms: Option<i32>,
    advertised_format: Option<String>,
    buffer_size_ms: Option<i32>,
}

impl Create {
    fn check(self) -> Result<NewPlayer> {
        Ok(NewPlayer {
            name: self.name,
            device: self.device.unwrap_or_default(),
            server: server(self.server_url)?,
            volume: in_range("Volume", self.volume.unwrap_or(75), 0..=100, "")?,
            delay_ms: in_range(
                "DelayMs",
                self.delay_ms.unwrap_or(0),
                0..=5000,
                " milliseconds",
            )?,
            advertised_format: filled(self.advertised_format),
            buffer_size_ms: self.buffer_size_ms.unwrap_or(100),
        })
    }
}

fn filled(text: Option<String>) -> Option<String> {
    text.filter(|text| !text.trim().is_empty())
}

fn server(url: Option<String>) -> Result<Option<String>> {
    filled(url)
        .map(|url| server_url(&url).map_err(Error::bad_request))
        .transpose()
}

async fn create(
    State(app): Shared,
    Body(request): Body<Create>,
) -> Result<(StatusCode, Json<Value>)> {
    let player = app.players.create(&app, request.check()?, None).await?;
    Ok((StatusCode::CREATED, Json(player)))
}

#[derive(Deserialize)]
struct CreateMany {
    #[serde(default)]
    players: Vec<OnboardingPlayer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OnboardingPlayer {
    #[serde(flatten)]
    player: Create,
    request_id: Option<[u32; 4]>,
}

async fn create_many(State(app): Shared, Body(request): Body<CreateMany>) -> Result<Json<Value>> {
    if request.players.is_empty() {
        return Err(Error::bad_request("No players specified"));
    }
    let total = request.players.len();
    let (mut created, mut failed) = (Vec::new(), Vec::new());
    let mut created_indices = Vec::new();
    for (index, entry) in request.players.into_iter().enumerate() {
        let OnboardingPlayer { player, request_id } = entry;
        let name = player.name.clone();
        let result = match player.check() {
            Ok(player) => app.players.create(&app, player, request_id).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(_) => {
                created.push(name);
                created_indices.push(index);
            }
            Err(error) => failed.push(json!({ "name": name, "error": error.message })),
        }
    }
    Ok(Json(json!({
        "success": failed.is_empty(),
        "message": format!("Created {0} of {total} players, started {0}", created.len()),
        "createdCount": created.len(),
        "startedCount": created.len(),
        "failedCount": failed.len(),
        "started": created,
        "created": created,
        "createdIndices": created_indices,
        "failed": failed,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    name: Option<String>,
    device: Option<String>,
    server_url: Option<String>,
    volume: Option<i32>,
    advertised_format: Option<String>,
    buffer_size_ms: Option<i32>,
}

/// Fields that are missing stay as they are; empty text resets them.
async fn change(
    State(app): Shared,
    Path(name): Path<String>,
    Body(request): Body<Change>,
) -> Result<Json<Value>> {
    app.players.view(&app, &name)?;
    // Check everything first, so that nothing is half done.
    let volume = request
        .volume
        .map(|v| in_range("Volume", v, 0..=100, ""))
        .transpose()?;
    let new_server = match request.server_url {
        Some(url) => Some(server(Some(url))?),
        None => None,
    };
    let old_device = app
        .saved_players
        .read(|players| players.get(&name).map(|player| player.device.clone()));
    if let Some(device) = &request.device {
        // A device that is unplugged right now may stay assigned.
        if !device.is_empty() && old_device.as_ref() != Some(device) {
            app.devices.get(device)?;
        }
    }

    let new_name = filled(request.name);
    let (name, restart) = app
        .players
        .change_config(
            &app,
            &name,
            new_name.as_deref(),
            volume.map(|v| v as u8),
            |player| {
                let mut restart = false;
                if let Some(device) = request.device {
                    restart |= player.device != device;
                    player.device = device;
                }
                if let Some(server) = new_server {
                    restart |= player.server != server;
                    player.server = server;
                }
                if let Some(format) = request.advertised_format {
                    let format = filled(Some(format));
                    restart |= player.advertised_format != format;
                    player.advertised_format = format;
                }
                if let Some(size) = request.buffer_size_ms {
                    player.buffer_size_ms = size;
                }
                restart
            },
        )
        .await?;
    Ok(Json(json!({
        "success": true,
        "message": if restart {
            "Configuration updated. Restart required for changes to take effect."
        } else {
            "Player updated successfully."
        },
        "needsRestart": restart,
        "playerName": name,
    })))
}

fn save<R>(app: &App, name: &str, change: impl FnOnce(&mut PlayerConfig) -> R) -> Result<R> {
    let result = app
        .saved_players
        .update(|players| players.get_mut(name).map(change))?
        .ok_or_else(|| Error::not_found(format!("Player '{name}' not found")))?;
    app.players.changed();
    Ok(result)
}

async fn delete(State(app): Shared, Path(name): Path<String>) -> Result<Json<Value>> {
    app.players.delete(&app, &name).await?;
    Ok(success(format!("Player '{name}' deleted")))
}

async fn start(State(app): Shared, Path(name): Path<String>) -> Result<Json<Value>> {
    Ok(Json(app.players.start(&app, &name).await?))
}

async fn stop(State(app): Shared, Path(name): Path<String>) -> Result<Json<Value>> {
    app.players.stop(&name).await?;
    Ok(success(format!("Player '{name}' stopped")))
}

async fn restart(State(app): Shared, Path(name): Path<String>) -> Result<Json<Value>> {
    Ok(Json(app.players.restart(&app, &name).await?))
}

#[derive(Deserialize)]
struct Volume {
    volume: i32,
}

async fn volume(
    State(app): Shared,
    Path(name): Path<String>,
    Body(request): Body<Volume>,
) -> Result<Json<Value>> {
    let volume = in_range("Volume", request.volume, 0..=100, "")?;
    app.players.control(
        &app,
        &name,
        ControlUpdate {
            volume: Some(volume as u8),
            ..ControlUpdate::default()
        },
    )?;
    Ok(success(format!("Volume set to {volume}")))
}

async fn startup_volume(
    State(app): Shared,
    Path(name): Path<String>,
    Body(request): Body<Volume>,
) -> Result<Json<Value>> {
    let volume = in_range("Volume", request.volume, 0..=100, "")?;
    save(&app, &name, |player| player.volume = Some(volume))?;
    Ok(success(format!(
        "Startup volume set to {volume}% (takes effect on next restart)"
    )))
}

#[derive(Deserialize)]
struct Mute {
    muted: bool,
}

async fn mute(
    State(app): Shared,
    Path(name): Path<String>,
    Body(request): Body<Mute>,
) -> Result<Json<Value>> {
    app.players.control(
        &app,
        &name,
        ControlUpdate {
            muted: Some(request.muted),
            ..ControlUpdate::default()
        },
    )?;
    Ok(success(if request.muted { "Muted" } else { "Unmuted" }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Offset {
    delay_ms: i32,
}

async fn offset(
    State(app): Shared,
    Path(name): Path<String>,
    Body(request): Body<Offset>,
) -> Result<Json<Value>> {
    let delay = in_range("DelayMs", request.delay_ms, 0..=5000, " milliseconds")?;
    app.players.control(
        &app,
        &name,
        ControlUpdate {
            output_delay_ms: Some(delay as u16),
            ..ControlUpdate::default()
        },
    )?;
    Ok(success(format!("Output delay set to {delay}ms")))
}

#[derive(Deserialize)]
struct Enabled {
    enabled: bool,
}

async fn auto_resume(
    State(app): Shared,
    Path(name): Path<String>,
    Body(request): Body<Enabled>,
) -> Result<Json<Value>> {
    save(&app, &name, |player| player.auto_resume = request.enabled)?;
    let state = if request.enabled {
        "enabled"
    } else {
        "disabled"
    };
    Ok(success(format!("Auto-resume {state}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn player_edits_publish_volume_and_name_only_after_saving() {
        let (dir, app) = crate::line_in::tests::mock_app();
        let create_request =
            serde_json::from_value(json!({ "name": "Room", "volume": 30 })).unwrap();
        let _ = create(State(app.clone()), Body(create_request))
            .await
            .unwrap();
        let staging = dir.join("players.yaml.tmp");
        std::fs::create_dir(&staging).unwrap();
        let edit = |change| {
            super::change(
                State(app.clone()),
                Path("Room".into()),
                Body(serde_json::from_value(change).unwrap()),
            )
        };
        assert!(edit(json!({ "volume": 55 })).await.is_err());
        assert!(edit(json!({ "name": "Kitchen", "volume": 55 }))
            .await
            .is_err());
        let after_failure = app.players.view(&app, "Room").unwrap();
        assert!(app.players.view(&app, "Kitchen").is_err());
        std::fs::remove_dir(staging).unwrap();
        let Json(after_success) = edit(json!({ "name": "Kitchen", "volume": 55 }))
            .await
            .unwrap();
        let kitchen = app.players.view(&app, "Kitchen").unwrap();
        assert!(app.players.view(&app, "Room").is_err());
        app.players.stop("Kitchen").await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(after_failure["volume"], 30);
        assert_eq!(after_failure["startupVolume"], 30);
        assert_eq!(after_success["playerName"], "Kitchen");
        assert_eq!(kitchen["volume"], 55);
        assert_eq!(kitchen["startupVolume"], 55);
    }

    #[tokio::test]
    async fn onboarding_retries_acknowledge_saved_players_and_reject_other_duplicates() {
        let (dir, app) = crate::line_in::tests::mock_app();
        let request =
            |players| Body(serde_json::from_value(json!({ "players": players })).unwrap());
        let room = json!({ "name": "Room", "requestId": [1, 2, 3, 4], "volume": 30 });
        let Json(initial) = create_many(State(app.clone()), request(json!([room])))
            .await
            .unwrap();
        assert_eq!(initial["createdIndices"], json!([0]));
        app.players.stop("Room").await.unwrap();

        let Json(result) = create_many(
            State(app.clone()),
            request(json!([
                { "name": "Room" },
                { "name": "Room", "requestId": [5, 6, 7, 8] },
                room
            ])),
        )
        .await
        .unwrap();
        assert_eq!(result["createdIndices"], json!([2]));
        assert_eq!(result["failedCount"], 2);
        let views = app.players.views(&app);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0]["state"], "Stopped");
        let saved = crate::config::YamlFile::<crate::config::Players>::load(&dir, "players.yaml");
        assert_eq!(
            saved.read(|players| players["Room"].onboarding_request_id),
            Some([1, 2, 3, 4])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
