use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{in_range, Body, Shared};
use crate::app::App;
use crate::audio::tone;
use crate::devices::{change_settings, refresh, set_volume, Device};
use crate::error::{Error, Result};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/devices", get(list))
        .route("/devices/refresh", post(scan))
        .route("/devices/{id}", get(one))
        .route("/devices/{id}/alias", put(alias))
        .route("/devices/{id}/hidden", put(hidden))
        .route("/devices/{id}/max-volume", put(max_volume))
        .route("/devices/{id}/hid-status", get(hid_status))
        .route("/devices/{id}/hid-buttons", put(hid_buttons))
        .route("/devices/{id}/test-tone", post(test_tone))
}

fn backend(app: &App) -> &'static str {
    if app.env.mock {
        "mock"
    } else {
        "pulse"
    }
}

async fn list(State(app): Shared) -> Json<Value> {
    let devices = app.devices.list();
    let default = devices
        .iter()
        .find(|device| device.is_default)
        .map(|device| device.id.clone());
    Json(json!({
        "count": devices.len(),
        "devices": devices,
        "defaultDevice": default,
        "backend": backend(&app),
    }))
}

async fn scan(State(app): Shared) -> Result<Json<Value>> {
    let devices = refresh(&app).await?;
    Ok(Json(json!({
        "message": "Device list refreshed",
        "count": devices.len(),
        "devices": devices,
        "backend": backend(&app),
    })))
}

async fn one(State(app): Shared, Path(id): Path<String>) -> Result<Json<Device>> {
    Ok(Json(app.devices.get(&id)?))
}

#[derive(Deserialize)]
struct Alias {
    alias: Option<String>,
}

async fn alias(
    State(app): Shared,
    Path(id): Path<String>,
    Body(request): Body<Alias>,
) -> Result<Json<Value>> {
    let alias = request.alias.filter(|alias| !alias.trim().is_empty());
    let device = change_settings(&app, &id, |settings| settings.alias.clone_from(&alias))?;
    let message = match &alias {
        Some(alias) => format!("Alias set to '{alias}'"),
        None => "Alias cleared".into(),
    };
    Ok(Json(json!({
        "success": true, "deviceId": id, "deviceKey": device.key(), "alias": alias, "message": message,
    })))
}

#[derive(Deserialize)]
struct Hidden {
    hidden: bool,
}

async fn hidden(
    State(app): Shared,
    Path(id): Path<String>,
    Body(Hidden { hidden }): Body<Hidden>,
) -> Result<Json<Value>> {
    let device = change_settings(&app, &id, |settings| settings.hidden = hidden)?;
    let message = if hidden {
        "Device hidden from player creation"
    } else {
        "Device unhidden"
    };
    Ok(Json(json!({
        "success": true, "deviceId": id, "deviceKey": device.key(), "hidden": hidden, "message": message,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MaxVolume {
    max_volume: Option<i32>,
}

async fn max_volume(
    State(app): Shared,
    Path(id): Path<String>,
    Body(request): Body<MaxVolume>,
) -> Result<Json<Value>> {
    let limit = request
        .max_volume
        .map(|v| in_range("MaxVolume", v, 0..=100, ""))
        .transpose()?;
    let device = change_settings(&app, &id, |settings| settings.max_volume = limit)?;
    if let Some(limit) = limit {
        set_volume(&app, &id, limit).await?;
    }
    let message = match limit {
        Some(limit) => format!("Max volume set to {limit}%"),
        None => "Max volume limit cleared".into(),
    };
    Ok(Json(json!({
        "success": true, "deviceId": id, "deviceKey": device.key(), "maxVolume": limit, "message": message,
    })))
}

const NO_BUTTONS: &str = "Volume buttons are not supported in this version.";

async fn hid_status(State(app): Shared, Path(id): Path<String>) -> Result<Json<Value>> {
    app.devices.get(&id)?;
    Ok(Json(json!({
        "deviceId": id,
        "hidButtonsAvailable": false,
        "hidButtonsEnabled": false,
        "inputDevicePath": null,
        "moduleIndex": null,
        "errorMessage": null,
    })))
}

async fn hid_buttons() -> Error {
    Error::new(StatusCode::NOT_IMPLEMENTED, NO_BUTTONS)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tone {
    frequency_hz: Option<i32>,
    duration_ms: Option<i32>,
    channel_name: Option<String>,
}

impl Tone {
    pub fn channel(&self) -> Option<&str> {
        self.channel_name
            .as_deref()
            .filter(|channel| !channel.is_empty())
    }

    /// Returns frequency and duration.
    pub async fn play(&self, app: &App, id: &str, channel: Option<&str>) -> Result<(i32, i32)> {
        let device = app.devices.get(id)?;
        let frequency = in_range(
            "FrequencyHz",
            self.frequency_hz.unwrap_or(1000),
            20..=20_000,
            "",
        )?;
        let duration = in_range(
            "DurationMs",
            self.duration_ms.unwrap_or(1500),
            100..=10_000,
            "",
        )?;
        if let (Some(channel), Some(map)) = (channel, &device.channel_map) {
            if !map.iter().any(|name| name == channel) {
                return Err(Error::bad_request(format!(
                    "Channel '{channel}' not found on device. Available channels: {}",
                    map.join(", ")
                )));
            }
        }
        let _playing = app
            .test_tone
            .try_lock()
            .map_err(|_| Error::conflict("A test tone is already playing"))?;
        tracing::info!("Test tone on {id}, channel {}", channel.unwrap_or("all"));
        if app.env.mock {
            tokio::time::sleep(Duration::from_millis(100)).await;
        } else {
            tone::play(id, frequency as u32, duration as u32, channel)
                .await
                .map_err(Error::internal)?;
        }
        Ok((frequency, duration))
    }
}

async fn test_tone(
    State(app): Shared,
    Path(id): Path<String>,
    Body(tone): Body<Tone>,
) -> Result<Json<Value>> {
    let device = app.devices.get(&id)?;
    let (frequency, duration) = tone.play(&app, &id, tone.channel()).await?;
    Ok(Json(json!({
        "success": true,
        "message": "Test tone played successfully",
        "deviceId": id,
        "deviceName": device.name,
        "frequencyHz": frequency,
        "durationMs": duration,
        "channelName": tone.channel(),
    })))
}
