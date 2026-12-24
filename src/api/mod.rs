//! The REST API of the web UI, compatible with the C# version.

mod devices;
mod diagnostics;
mod logs;
mod players;
mod system;

use std::sync::Arc;

use axum::extract::{FromRequest, Request, State, WebSocketUpgrade};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app::App;
use crate::error::{Error, Result};
use crate::signalr;

type Shared = State<Arc<App>>;

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .merge(system::routes())
        .merge(players::routes())
        .merge(devices::routes())
        .merge(logs::routes())
        .merge(diagnostics::routes())
        // shortcut: empty lists for what is not built yet, replace with phases 2 to 4 of docs/design.md.
        .route(
            "/cards",
            get(|| async { Json(json!({ "cards": [], "count": 0 })) }),
        )
        .route(
            "/sinks",
            get(|| async { Json(json!({ "sinks": [], "count": 0 })) }),
        )
        .route(
            "/triggers",
            get(|| async { Json(json!({ "enabled": false, "boards": [], "totalChannels": 0 })) }),
        )
        .route(
            "/triggers/devices/all",
            get(|| async { Json(json!({ "devices": [], "count": 0 })) }),
        )
        .route("/line-ins", get(|| async { Json(json!([])) }))
        .route("/line-ins/devices", get(|| async { Json(json!([])) }))
        .fallback(unknown)
        .method_not_allowed_fallback(unknown);
    Router::new()
        .nest("/api", api)
        .route("/healthz", get(|| async { "Healthy" }))
        .route("/hubs/status/negotiate", post(signalr::negotiate))
        .route("/hubs/logs/negotiate", post(signalr::negotiate))
        .route("/hubs/status", get(status_hub))
        .route("/hubs/logs", get(logs_hub))
        .fallback_service(ServeDir::new(&app.env.web_root))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, must-revalidate"),
        ))
        .with_state(app)
}

async fn unknown(request: Request) -> Error {
    let area = request
        .uri()
        .path()
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or_default();
    match area {
        "cards" | "sinks" | "triggers" | "line-ins" => Error::new(
            StatusCode::NOT_IMPLEMENTED,
            "Not supported yet in this version.",
        ),
        _ => Error::not_found("Unknown API address"),
    }
}

async fn status_hub(State(app): Shared, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|socket| async move { app.status.serve(socket, || app.greeting()).await })
}

async fn logs_hub(State(app): Shared, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|socket| async move {
        let recent = || {
            let entries = app.logs.find("", "", "");
            let recent = &entries[entries.len().saturating_sub(50)..];
            vec![signalr::invocation("InitialLogs", &[json!(recent)])]
        };
        app.logs.hub.serve(socket, recent).await;
    })
}

/// A JSON body. A missing body counts as an empty object.
struct Body<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = Error;

    async fn from_request(request: Request, state: &S) -> Result<Self> {
        let bytes = axum::body::Bytes::from_request(request, state)
            .await
            .map_err(|error| Error::bad_request(error.to_string()))?;
        let bytes: &[u8] = if bytes.is_empty() { b"{}" } else { &bytes };
        serde_json::from_slice(bytes)
            .map(Self)
            .map_err(|error| Error::bad_request(format!("Invalid request: {error}")))
    }
}

fn success(message: impl Into<String>) -> Json<Value> {
    Json(json!({ "success": true, "message": message.into() }))
}

fn in_range(
    name: &str,
    value: i32,
    range: std::ops::RangeInclusive<i32>,
    unit: &str,
) -> Result<i32> {
    if range.contains(&value) {
        Ok(value)
    } else {
        Err(Error::bad_request(format!(
            "{name} must be between {} and {}{unit}.",
            range.start(),
            range.end()
        )))
    }
}
