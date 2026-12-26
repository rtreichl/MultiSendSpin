use std::path::Path as File;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::devices::Tone;
use super::{in_range, success, Body, Shared};
use crate::app::App;
use crate::config::{ChannelMapping, SinkConfig, SinkType};
use crate::default_pa;
use crate::error::{Error, Result};
use crate::sinks;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/sinks", get(list))
        .route("/sinks/channels", get(channels))
        .route("/sinks/combine", post(combine))
        .route("/sinks/remap", post(remap))
        .route("/sinks/import", post(import))
        .route("/sinks/import/scan", get(scan))
        .route("/sinks/import/status", get(import_status))
        .route("/sinks/{name}", get(one).delete(delete))
        .route("/sinks/{name}/status", get(status))
        .route("/sinks/{name}/reload", post(reload))
        .route("/sinks/{name}/volume", put(volume))
        .route("/sinks/{name}/test-tone", post(test_tone))
}

async fn list(State(app): Shared) -> Json<Value> {
    let sinks = sinks::views(&app);
    Json(json!({ "count": sinks.len(), "sinks": sinks }))
}

async fn channels() -> Json<Value> {
    let all = [
        "front-left",
        "front-right",
        "rear-left",
        "rear-right",
        "front-center",
        "lfe",
        "side-left",
        "side-right",
    ];
    Json(json!({
        "stereo": all[..2],
        "quad": all[..4],
        "surround51": all[..6],
        "surround71": all,
        "all": all,
    }))
}

async fn one(State(app): Shared, Path(name): Path<String>) -> Result<Json<Value>> {
    Ok(Json(sinks::one(&app, &name)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Request {
    name: String,
    description: Option<String>,
    slaves: Option<Vec<String>>,
    master_sink: Option<String>,
    channels: u8,
    channel_mappings: Option<Vec<ChannelMapping>>,
    remix: bool,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: None,
            slaves: None,
            master_sink: None,
            channels: 2,
            channel_mappings: None,
            remix: false,
        }
    }
}

type Created = Result<(StatusCode, Json<Value>)>;

async fn combine(State(app): Shared, Body(request): Body<Request>) -> Created {
    let sink = SinkConfig {
        name: request.name,
        kind: SinkType::Combine,
        description: request.description,
        slaves: Some(request.slaves.unwrap_or_default()),
        ..SinkConfig::default()
    };
    Ok((StatusCode::CREATED, Json(sinks::create(&app, sink).await?)))
}

async fn remap(State(app): Shared, Body(request): Body<Request>) -> Created {
    let sink = SinkConfig {
        name: request.name,
        kind: SinkType::Remap,
        description: request.description,
        master_sink: request.master_sink,
        channels: request.channels,
        channel_mappings: request.channel_mappings,
        remix: request.remix,
        remix_explicit: request.remix.then_some(true),
        ..SinkConfig::default()
    };
    Ok((StatusCode::CREATED, Json(sinks::create(&app, sink).await?)))
}

async fn delete(State(app): Shared, Path(name): Path<String>) -> Result<Json<Value>> {
    sinks::delete(&app, &name).await?;
    Ok(success(format!("Zone '{name}' deleted")))
}

async fn status(State(app): Shared, Path(name): Path<String>) -> Result<Json<Value>> {
    let sink = sinks::one(&app, &name)?;
    Ok(Json(json!({
        "name": name,
        "isLoaded": sinks::is_loaded(&app, &name),
        "moduleIndex": sink["moduleIndex"],
        "state": sink["state"],
    })))
}

async fn reload(State(app): Shared, Path(name): Path<String>) -> Result<Json<Value>> {
    Ok(Json(sinks::reload(&app, &name).await?))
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
    sinks::set_volume(&app, &name, volume).await?;
    Ok(Json(
        json!({ "success": true, "name": name, "volume": volume }),
    ))
}

async fn test_tone(
    State(app): Shared,
    Path(name): Path<String>,
    Body(tone): Body<Tone>,
) -> Result<Json<Value>> {
    let sink = sinks::require_loaded(&app, &name)?;
    let channel = tone.channel();
    let maps = sink.channel_mappings.iter().flatten();
    let direct = channel.and_then(|channel| {
        let map = maps.clone().find(|map| map.output_channel == channel)?;
        Some((sink.master_sink.as_deref()?, map.master_channel.as_str()))
    });
    let (frequency, duration) = match direct {
        Some((master, channel)) => tone.play(&app, master, Some(channel)).await?,
        None => tone.play(&app, &name, channel).await?,
    };
    let mut answer = json!({
        "success": true,
        "message": "Test tone played successfully",
        "sinkName": name,
        "frequencyHz": frequency,
        "durationMs": duration,
    });
    if let Some((master, master_channel)) = direct {
        answer["masterSink"] = json!(master);
        answer["masterChannel"] = json!(master_channel);
    } else {
        answer["pulseAudioSinkName"] = json!(name);
        answer["channelName"] = json!(channel);
    }
    Ok(Json(answer))
}

async fn scan() -> Json<Value> {
    let text = std::fs::read_to_string(default_pa::FILE).unwrap_or_default();
    let found: Vec<_> = default_pa::scan(&text)
        .into_iter()
        .map(|found| {
            let mut preview: String = found.text.chars().take(80).collect();
            if preview.len() < found.text.len() {
                preview += "...";
            }
            json!({
                "lineNumber": found.lines.0,
                "type": found.sink.kind,
                "name": found.sink.name,
                "description": found.sink.description,
                "slaves": found.sink.slaves,
                "masterSink": found.sink.master_sink,
                "preview": preview,
            })
        })
        .collect();
    Json(json!({ "found": found.len(), "sinks": found }))
}

async fn import_status() -> Json<Value> {
    let writable = std::fs::OpenOptions::new()
        .append(true)
        .open(default_pa::FILE);
    Json(json!({
        "available": File::new(default_pa::FILE).exists(),
        "writable": writable.is_ok(),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Import {
    line_numbers: Vec<usize>,
}

async fn import(State(app): Shared, Body(request): Body<Import>) -> Result<Json<Value>> {
    let text = std::fs::read_to_string(default_pa::FILE)
        .map_err(|_| Error::bad_request("default.pa is not available"))?;
    let found = default_pa::scan(&text);
    let (mut imported, mut errors) = (Vec::new(), Vec::new());
    for line in request.line_numbers {
        let Some(found) = found.iter().find(|found| found.lines.0 == line) else {
            errors.push(format!("Line {line}: not found"));
            continue;
        };
        let name = &found.sink.name;
        if let Err(error) = sinks::create(&app, found.sink.clone()).await {
            errors.push(format!("{name}: {error}"));
            continue;
        }
        imported.push(name.clone());
        if let Err(error) = default_pa::comment_out(File::new(default_pa::FILE), found.lines) {
            errors.push(format!(
                "{name}: imported, but {} could not be changed: {error}",
                default_pa::FILE
            ));
        }
    }
    Ok(Json(json!({ "imported": imported, "errors": errors })))
}
