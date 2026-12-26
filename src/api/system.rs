use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{Body, Shared};
use crate::app::App;
use crate::config::Onboarding;
use crate::error::{Error, Result};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/", get(info))
        .route("/health", get(health))
        .route(
            "/startup",
            get(|State(app): Shared| async move { Json(app.startup()) }),
        )
        .route("/settings/buffer", get(buffer).put(set_buffer))
        .route("/mqtt", get(mqtt).put(set_mqtt))
        .route(
            "/onboarding/status",
            get(|State(app): Shared| async move { Json(onboarding(&app)) }),
        )
        .route("/onboarding/complete", post(complete))
        .route("/onboarding/skip", post(skip))
        .route("/onboarding/reset", post(reset))
}

async fn info(State(app): Shared) -> Json<Value> {
    Json(json!({
        "service": "multisendspin",
        "description": "Sendspin-only Multi-Room Audio Controller",
        "version": app.env.version,
        "build": app.env.build,
        "endpoints": {
            "health": "/api/health",
            "players": "/api/players",
            "devices": "/api/devices",
            "sinks": "/api/sinks",
            "cards": "/api/cards",
            "logs": "/api/logs",
            "triggers": "/api/triggers",
        },
    }))
}

async fn health(State(app): Shared) -> (StatusCode, Json<Value>) {
    let (code, status) = match app.healthy() {
        true => (StatusCode::OK, "healthy"),
        false => (StatusCode::SERVICE_UNAVAILABLE, "unhealthy"),
    };
    let answer = json!({
        "status": status,
        "timestamp": jiff::Timestamp::now().to_string(),
        "version": app.env.version,
    });
    (code, Json(answer))
}

fn buffer_info(app: &App) -> Value {
    let seconds = app.settings.read(|settings| settings.buffer_seconds);
    let players = app.saved_players.read(|players| players.len());
    let estimates: Vec<_> = [48_000u32, 96_000, 192_000]
        .into_iter()
        .map(|rate| {
            // Decoded stereo audio takes 4 bytes per sample.
            let bytes = f64::from(seconds) * f64::from(rate) * 2.0 * 4.0;
            let megabytes = (bytes / 1_048_576.0 * 10.0).round() / 10.0;
            json!({
                "sampleRate": rate,
                "label": format!("{} kHz", rate / 1000),
                "perPlayerMb": megabytes,
                "totalMb": megabytes * players as f64,
            })
        })
        .collect();
    json!({ "bufferSeconds": seconds, "playerCount": players, "memoryEstimates": estimates })
}

async fn buffer(State(app): Shared) -> Json<Value> {
    Json(buffer_info(&app))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Buffer {
    buffer_seconds: u32,
}

async fn set_buffer(State(app): Shared, Body(request): Body<Buffer>) -> Result<Json<Value>> {
    if !matches!(request.buffer_seconds, 5 | 10 | 15 | 20 | 25 | 30) {
        return Err(Error::bad_request(
            "Buffer size must be 5, 10, 15, 20, 25, or 30 seconds.",
        ));
    }
    app.settings
        .update(|settings| settings.buffer_seconds = request.buffer_seconds)?;
    let mut answer = buffer_info(&app);
    answer["success"] = true.into();
    answer["message"] = "Buffer size updated. Restart players to apply the new buffer size.".into();
    Ok(Json(answer))
}

async fn mqtt(State(app): Shared) -> Json<Value> {
    Json(app.mqtt.view())
}

async fn set_mqtt(
    State(app): Shared,
    Body(request): Body<crate::mqtt::Change>,
) -> Result<Json<Value>> {
    app.mqtt.change(request)?;
    Ok(mqtt(State(app)).await)
}

fn onboarding(app: &App) -> Value {
    let no_players = app.saved_players.read(|players| players.is_empty());
    app.onboarding.read(|state| {
        json!({
            "completed": state.completed,
            "completedAt": state.completed_at,
            "devicesConfigured": state.devices_configured,
            "playersCreated": state.players_created,
            "appVersion": state.app_version,
            "shouldShow": !state.completed && no_players,
        })
    })
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Completed {
    devices_configured: u32,
    players_created: u32,
}

async fn complete(State(app): Shared, Body(request): Body<Completed>) -> Result<Json<Value>> {
    finish(&app, request, "Onboarding completed")
}

async fn skip(State(app): Shared) -> Result<Json<Value>> {
    finish(&app, Completed::default(), "Onboarding skipped")
}

fn finish(app: &App, request: Completed, message: &str) -> Result<Json<Value>> {
    app.onboarding.update(|state| {
        *state = Onboarding {
            completed: true,
            completed_at: Some(jiff::Timestamp::now().to_string()),
            devices_configured: request.devices_configured,
            players_created: request.players_created,
            app_version: Some(app.env.version.clone()),
        }
    })?;
    Ok(Json(
        json!({ "success": true, "message": message, "status": onboarding(app) }),
    ))
}

async fn reset(State(app): Shared) -> Result<Json<Value>> {
    app.onboarding
        .update(|state| *state = Onboarding::default())?;
    Ok(Json(json!({
        "success": true,
        "message": "Onboarding reset. Wizard will show on next page load.",
        "status": onboarding(&app),
    })))
}
