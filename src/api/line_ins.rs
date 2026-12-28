use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{Body, Shared};
use crate::app::App;
use crate::audio::pactl::Source;
use crate::error::Result;
use crate::line_in;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/line-ins", get(list).post(add))
        .route("/line-ins/devices", get(inputs))
        .route("/line-ins/{id}", delete(remove).put(change))
}

async fn list(State(app): Shared) -> impl IntoResponse {
    let views = app.line_ins.views().await;
    ([(header::CACHE_CONTROL, "no-store")], Json(views))
}

async fn inputs(State(app): Shared) -> Result<Json<Vec<Source>>> {
    line_in::inputs(&app).await.map(Json)
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct NewLineIn {
    name: String,
    device: String,
    server: Option<String>,
    server_id: String,
    auto_start: bool,
}

async fn add(State(app): Shared, Body(new): Body<NewLineIn>) -> Result<Json<Value>> {
    app.line_ins
        .add(
            &app,
            &new.name,
            &new.device,
            new.server.as_deref(),
            &new.server_id,
            new.auto_start,
        )
        .await?;
    Ok(Json(json!({ "success": true })))
}

async fn change(
    State(app): Shared,
    Path(id): Path<String>,
    Body(change): Body<line_in::Change>,
) -> Result<Json<Value>> {
    app.line_ins.change(&app, &id, change).await?;
    Ok(Json(json!({ "success": true })))
}

async fn remove(State(app): Shared, Path(id): Path<String>) -> Result<StatusCode> {
    app.line_ins.delete(&app, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}
