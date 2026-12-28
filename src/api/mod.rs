//! The REST API of the web UI, compatible with the C# version.

mod auth;
mod cards;
mod devices;
mod diagnostics;
mod line_ins;
mod logs;
mod players;
mod sinks;
mod system;
mod triggers;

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
        .merge(cards::routes())
        .merge(sinks::routes())
        .merge(logs::routes())
        .merge(diagnostics::routes())
        .merge(triggers::routes())
        .merge(line_ins::routes())
        .fallback(unknown)
        .method_not_allowed_fallback(unknown);
    let env = &app.env;
    let proxy = env.proxy.ok().flatten();
    let guard = auth::Guard::new(env.password.clone(), env.haos, env.port, proxy);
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
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(guard),
            auth::check,
        ))
        .with_state(app)
}

async fn unknown() -> Error {
    Error::not_found("Unknown API address")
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
        let json_content = request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(|value| value.trim().to_ascii_lowercase())
            .is_some_and(|value| {
                value == "application/json"
                    || value.starts_with("application/") && value.ends_with("+json")
            });
        let bytes = axum::body::Bytes::from_request(request, state)
            .await
            .map_err(|error| Error::bad_request(error.to_string()))?;
        if !bytes.is_empty() && !json_content {
            return Err(Error::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Send the request body as JSON.",
            ));
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nonempty_api_bodies_require_a_json_content_type() {
        for content_type in [
            None,
            Some("text/plain"),
            Some("application/json; charset=utf-8"),
        ] {
            let mut request = Request::new(axum::body::Body::from("{}"));
            if let Some(content_type) = content_type {
                request
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            }
            let result = Body::<Value>::from_request(request, &()).await;
            if content_type.is_some_and(|value| value.starts_with("application/json")) {
                assert!(result.is_ok());
            } else {
                assert!(
                    matches!(result, Err(error) if error.status == StatusCode::UNSUPPORTED_MEDIA_TYPE)
                );
            }
        }
        assert!(
            Body::<Value>::from_request(Request::new(axum::body::Body::empty()), &())
                .await
                .is_ok()
        );
    }
}
