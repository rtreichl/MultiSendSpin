use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{in_range, success, Body, Shared};
use crate::app::App;
use crate::cards;
use crate::error::Result;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/cards", get(list))
        .route("/cards/saved", get(saved))
        .route("/cards/{card}", get(one))
        .route("/cards/{card}/saved", delete(forget))
        .route("/cards/{card}/profile", put(profile))
        .route("/cards/{card}/mute", put(mute))
        .route("/cards/{card}/boot-mute", put(boot_mute))
        .route("/cards/{card}/max-volume", put(max_volume))
}

async fn list(State(app): Shared) -> Result<Json<Value>> {
    let cards = cards::views(&app).await?;
    Ok(Json(json!({ "count": cards.len(), "cards": cards })))
}

async fn one(State(app): Shared, Path(card): Path<String>) -> Result<Json<Value>> {
    Ok(Json(cards::one(&app, &card).await?))
}

async fn saved(State(app): Shared) -> Json<Value> {
    Json(cards::saved(&app))
}

async fn forget(State(app): Shared, Path(card): Path<String>) -> Result<Json<Value>> {
    cards::remove_saved(&app, &card).await?;
    Ok(success(format!("Saved profile for '{card}' removed.")))
}

#[derive(Deserialize)]
struct Profile {
    profile: String,
}

async fn profile(
    State(app): Shared,
    Path(card): Path<String>,
    Body(request): Body<Profile>,
) -> Result<Json<Value>> {
    let changed = cards::set_profile(&app, &card, &request.profile).await?;
    Ok(Json(changed))
}

#[derive(Deserialize)]
struct Mute {
    muted: bool,
}

async fn mute(
    State(app): Shared,
    Path(card): Path<String>,
    Body(Mute { muted }): Body<Mute>,
) -> Result<Json<Value>> {
    Ok(Json(cards::set_mute(&app, &card, muted).await?))
}

async fn boot_mute(
    State(app): Shared,
    Path(card): Path<String>,
    Body(Mute { muted }): Body<Mute>,
) -> Result<Json<Value>> {
    Ok(Json(cards::set_boot_mute(&app, &card, muted).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MaxVolume {
    max_volume: Option<i32>,
}

async fn max_volume(
    State(app): Shared,
    Path(card): Path<String>,
    Body(request): Body<MaxVolume>,
) -> Result<Json<Value>> {
    let limit = request
        .max_volume
        .map(|volume| in_range("MaxVolume", volume, 0..=100, ""))
        .transpose()?;
    Ok(Json(cards::set_max_volume(&app, &card, limit).await?))
}
