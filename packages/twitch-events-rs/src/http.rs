//! The address that the uptime monitor asks. Port of `health-app.ts`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{ALLOW, CONTENT_TYPE};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use serde_json::json;

use crate::Events;

pub fn router(events: Arc<Events>) -> Router {
    Router::new().fallback(health).with_state(events)
}

async fn health(State(events): State<Arc<Events>>, request: Request) -> Response {
    let path = request.uri().path();
    if !path.strip_suffix('/').unwrap_or(path).eq_ignore_ascii_case("/webhook") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match *request.method() {
        Method::GET | Method::HEAD => {
            let connected = events.clients.load(Ordering::Relaxed) > 0;
            let body = json!({ "eventsConnected": connected, "status": "ok" }).to_string();
            ([(CONTENT_TYPE, "application/json; charset=utf-8")], body).into_response()
        }
        Method::OPTIONS => ([(ALLOW, "GET,HEAD")], Body::from("GET,HEAD")).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
