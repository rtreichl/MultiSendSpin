//! Relay boards. Every address exists twice, because ids with slashes do not fit into a path.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{success, Body, Shared};
use crate::app::App;
use crate::config::{BoardType, GpioSettings, TriggerConfig};
use crate::error::{Error, Result};
use crate::triggers::BoardChange;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route(
            "/triggers",
            get(|State(app): Shared| async move { Json(status(&app)) }),
        )
        .route("/triggers/enabled", put(enable))
        .route("/triggers/devices/all", get(devices))
        .route("/triggers/boards", post(add))
        .route(
            "/triggers/boards/{id}",
            get(|State(app): Shared, Path(id): Path<String>| async move { board(&app, &id) })
                .put(|app: Shared, Path(id): Path<String>, body| change(app, id, body))
                .delete(|app: Shared, Path(id): Path<String>| remove(app, id)),
        )
        .route(
            "/triggers/boards/settings",
            put(|app: Shared, Query(at): Query<BoardAt>, body| change(app, at.board_id, body)),
        )
        .route(
            "/triggers/boards/remove",
            axum::routing::delete(|app: Shared, Query(at): Query<BoardAt>| {
                remove(app, at.board_id)
            }),
        )
        .route(
            "/triggers/boards/{id}/reconnect",
            post(|app: Shared, Path(id): Path<String>| reconnect(app, id)),
        )
        .route(
            "/triggers/boards/reconnect",
            post(|app: Shared, Query(at): Query<BoardAt>| reconnect(app, at.board_id)),
        )
        .route(
            "/triggers/boards/{id}/{channel}",
            put(|app: Shared, Path((id, channel)), body| configure(app, id, channel, body))
                .delete(|app: Shared, Path((id, channel))| unassign(app, id, channel)),
        )
        .route(
            "/triggers/boards/channel",
            put(|app: Shared, Query(at): Query<ChannelAt>, body| {
                configure(app, at.board_id, at.channel, body)
            }),
        )
        .route(
            "/triggers/boards/{id}/{channel}/test",
            post(|app: Shared, Path((id, channel)), body| test(app, id, channel, body)),
        )
        .route(
            "/triggers/boards/test",
            post(|app: Shared, Query(at): Query<ChannelAt>, body| {
                test(app, at.board_id, at.channel, body)
            }),
        )
        .route("/triggers/boards/{id}/{channel}/override", put(hold))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoardAt {
    board_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChannelAt {
    board_id: String,
    channel: u8,
}

fn sink_name(app: &App) -> impl Fn(&str) -> String + '_ {
    |id| app.devices.label(id)
}

fn status(app: &App) -> Value {
    app.triggers.status(sink_name(app))
}

fn board(app: &App, id: &str) -> Result<Json<Value>> {
    app.triggers.board_status(id, sink_name(app)).map(Json)
}

fn trigger(app: &App, id: &str, channel: u8) -> Result<Json<Value>> {
    let mut board = app.triggers.board_status(id, sink_name(app))?;
    Ok(Json(board["triggers"][usize::from(channel) - 1].take()))
}

#[derive(Deserialize)]
struct Enable {
    enabled: bool,
}

async fn enable(State(app): Shared, Body(body): Body<Enable>) -> Result<Json<Value>> {
    app.triggers.set_enabled(body.enabled).await?;
    Ok(Json(status(&app)))
}

#[derive(Deserialize)]
struct Search {
    /// Asks unknown serial devices whether they are a relay board.
    #[serde(default)]
    search: bool,
}

async fn devices(State(app): Shared, Query(query): Query<Search>) -> Result<Json<Value>> {
    app.triggers.devices(query.search).await.map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Add {
    board_id: Option<String>,
    display_name: Option<String>,
    #[serde(default)]
    board_type: BoardType,
    #[serde(default = "eight")]
    channel_count: u8,
    #[serde(default)]
    pins_in_order: bool,
    gpio: Option<GpioSettings>,
}

fn eight() -> u8 {
    8
}

async fn add(State(app): Shared, Body(body): Body<Add>) -> Result<(StatusCode, Json<Value>)> {
    let id = app
        .triggers
        .add(
            body.board_id,
            body.display_name,
            body.board_type,
            body.channel_count,
            body.pins_in_order,
            body.gpio,
        )
        .await?;
    Ok((StatusCode::CREATED, board(&app, &id)?))
}

async fn change(
    State(app): Shared,
    id: String,
    Body(body): Body<BoardChange>,
) -> Result<Json<Value>> {
    app.triggers.change(&id, body).await?;
    board(&app, &id)
}

async fn remove(State(app): Shared, id: String) -> Result<Json<Value>> {
    app.triggers.remove(&id).await?;
    Ok(success(format!("Board '{id}' removed")))
}

async fn reconnect(State(app): Shared, id: String) -> Result<Json<Value>> {
    app.triggers.reconnect(&id).await?;
    board(&app, &id)
}

/// What is left out stays as it is, so that two pages do not undo each other's changes.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Configure {
    custom_sink_names: Option<Vec<String>>,
    custom_sink_name: Option<String>,
    off_delay_seconds: Option<i32>,
    on_delay_seconds: Option<f64>,
    zone_name: Option<String>,
}

impl Configure {
    fn check(&self) -> Result<()> {
        if let Some(delay) = self.off_delay_seconds {
            super::in_range("Turn off after", delay, 0..=3600, " seconds")?;
        }
        if (self.on_delay_seconds).is_some_and(|delay| !(0.0..=3600.0).contains(&delay)) {
            return Err(Error::bad_request(
                "Turn on after must be between 0 and 3600 seconds.",
            ));
        }
        Ok(())
    }

    fn apply(self, trigger: &mut TriggerConfig) {
        let one = self.custom_sink_name.map(|name| vec![name]);
        let several = self.custom_sink_names;
        if let Some(mut names) = several
            .filter(|names| !names.is_empty() || one.is_none())
            .or(one)
        {
            names.retain(|name| !name.trim().is_empty());
            trigger.custom_sink_names = names;
        }
        if let Some(delay) = self.off_delay_seconds {
            trigger.off_delay_seconds = delay as u32;
        }
        if let Some(delay) = self.on_delay_seconds {
            trigger.on_delay_seconds = delay;
        }
        if let Some(name) = self.zone_name {
            trigger.zone_name = Some(name).filter(|name| !name.is_empty());
        }
    }
}

async fn configure(
    State(app): Shared,
    id: String,
    channel: u8,
    Body(body): Body<Configure>,
) -> Result<Json<Value>> {
    body.check()?;
    let change = |trigger: &mut TriggerConfig| body.apply(trigger);
    app.triggers.configure(&id, channel, change).await?;
    trigger(&app, &id, channel)
}

async fn unassign(State(app): Shared, id: String, channel: u8) -> Result<Json<Value>> {
    let reset = |trigger: &mut TriggerConfig| *trigger = TriggerConfig::default();
    app.triggers.configure(&id, channel, reset).await?;
    Ok(success(format!(
        "Trigger channel {id}/{channel} unassigned"
    )))
}

#[derive(Deserialize)]
struct Switch {
    on: bool,
}

async fn test(
    State(app): Shared,
    id: String,
    channel: u8,
    Body(body): Body<Switch>,
) -> Result<Json<Value>> {
    app.triggers.test(&id, channel, body.on).await?;
    let state = if body.on { "ON" } else { "OFF" };
    Ok(success(format!("Relay {id}/{channel} set to {state}")))
}

async fn hold(
    State(app): Shared,
    Path((id, channel)): Path<(String, u8)>,
    Body(body): Body<Switch>,
) -> Result<Json<Value>> {
    app.triggers.hold(&id, channel, body.on)?.await;
    let state = if body.on { "engaged" } else { "released" };
    Ok(Json(json!({
        "success": true,
        "message": format!("Override {state}."),
        "boardId": id,
        "channel": channel,
        "on": body.on,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_keeps_what_it_does_not_name() {
        let change = |body: Value| {
            let mut trigger = TriggerConfig {
                channel: 2,
                custom_sink_names: vec!["bad".into()],
                off_delay_seconds: 90,
                on_delay_seconds: 0.5,
                zone_name: Some("Bad".into()),
                ..TriggerConfig::default()
            };
            let body: Configure = serde_json::from_value(body).unwrap();
            body.check().map(|()| {
                body.apply(&mut trigger);
                (
                    trigger.custom_sink_names.join(","),
                    trigger.off_delay_seconds,
                    trigger.on_delay_seconds,
                    trigger.zone_name.unwrap_or_default(),
                )
            })
        };
        let is = |names: &str, off, on, zone: &str| (names.into(), off, on, zone.into());
        for (body, expected) in [
            (json!({ "channel": 2 }), is("bad", 90, 0.5, "Bad")),
            (json!({ "offDelaySeconds": 5 }), is("bad", 5, 0.5, "Bad")),
            (json!({ "onDelaySeconds": 0 }), is("bad", 90, 0.0, "Bad")),
            (json!({ "customSinkNames": [] }), is("", 90, 0.5, "Bad")),
            (
                json!({ "customSinkNames": ["wc", " "] }),
                is("wc", 90, 0.5, "Bad"),
            ),
            (
                json!({ "customSinkName": "wc", "zoneName": "" }),
                is("wc", 90, 0.5, ""),
            ),
        ] {
            assert_eq!(change(body.clone()).unwrap(), expected, "{body}");
        }
        for body in [
            json!({ "offDelaySeconds": 3601 }),
            json!({ "onDelaySeconds": -1 }),
        ] {
            assert!(change(body.clone()).is_err(), "{body}");
        }
    }
}
