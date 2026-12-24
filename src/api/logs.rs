use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{success, Shared};
use crate::app::App;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/logs", get(page).delete(clear))
        .route("/logs/download", get(download))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Filter {
    level: String,
    category: String,
    search: String,
    skip: usize,
    take: usize,
    newest_first: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            level: String::new(),
            category: String::new(),
            search: String::new(),
            skip: 0,
            take: 100,
            newest_first: true,
        }
    }
}

async fn page(State(app): Shared, Query(filter): Query<Filter>) -> Json<Value> {
    let mut entries = app
        .logs
        .find(&filter.level, &filter.category, &filter.search);
    if filter.newest_first {
        entries.reverse();
    }
    let total = entries.len();
    let take = filter.take.clamp(1, 500);
    let entries: Vec<_> = entries.into_iter().skip(filter.skip).take(take).collect();
    Json(json!({ "entries": entries, "totalCount": total, "skip": filter.skip, "take": take }))
}

async fn download(State(app): Shared, Query(filter): Query<Filter>) -> impl IntoResponse {
    let lines: Vec<_> = app
        .logs
        .find(&filter.level, &filter.category, &filter.search)
        .into_iter()
        .map(|e| format!("{}|{}|{}|{}", e.timestamp, e.level, e.category, e.message))
        .collect();
    let name = format!(
        "multisendspin-logs-{}.txt",
        jiff::Timestamp::now().strftime("%Y-%m-%d")
    );
    (attachment(&name), lines.join("\n"))
}

pub fn attachment(name: &str) -> [(header::HeaderName, String); 2] {
    [
        (header::CONTENT_TYPE, "text/plain; charset=utf-8".into()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        ),
    ]
}

async fn clear(State(app): Shared) -> Json<Value> {
    app.logs.clear();
    success("Logs cleared")
}
