//! The Socket.IO server that stream overlays, profiles and the dashboard connect to. Port of
//! the socket half of `gsi-server.ts`.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderValue, Method};
use axum::Router;
use dotabod_common::MAX_WAITING;
use futures_util::FutureExt;
use jiff::civil::Date;
use serde::Serialize;
use serde_json::{json, Value};
use socketioxide::extract::{AckSender, SocketRef, TryData};
use socketioxide::handler::ConnectHandler;
use socketioxide::SocketIo;
use tower_http::cors::{AllowHeaders, CorsLayer};

use crate::accounts::Who;
use crate::http::ALLOWED_ORIGINS;

const MAX_STATS_DAYS: f64 = 365.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    pub token: String,
    pub twitch_id: String,
}

/// A win/loss period picked in the dashboard. The outer `None` means it was left as saved, the
/// inner one that it was cleared.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window {
    pub days: Option<Option<u32>>,
    pub start: Option<Option<String>>,
}

pub trait Service: Send + Sync + 'static {
    /// Waits for a lookup of the same user that is already running.
    fn find(&self, who: Who<'_>) -> impl Future<Output = Option<Client>> + Send;

    /// Called when an overlay connects and on each of its heartbeats.
    fn overlay_seen(&self, token: &str);

    /// Sends the current state to an overlay that just connected.
    fn overlay_connected(&self, token: &str) -> impl Future<Output = ()> + Send;

    /// What to answer a profile or the dashboard. `None` if it could not be loaded.
    fn win_loss(&self, token: &str, window: Window) -> impl Future<Output = Option<Value>> + Send;
}

#[derive(Clone)]
pub struct Overlays(SocketIo);

/// The other end of `Overlays`. Messages sent before it runs reach nobody.
pub struct Server {
    io: SocketIo,
    routes: Router,
}

impl Overlays {
    pub fn new() -> (Self, Server) {
        let (sockets, io) = SocketIo::builder()
            .ping_interval(Duration::from_secs(15))
            .ping_timeout(Duration::from_secs(60))
            .max_buffer_size(MAX_WAITING)
            .build_svc();
        let routes = Router::new().route_service("/socket.io/", sockets);
        (Self(io.clone()), Server { io, routes })
    }

    /// Sends to every overlay of a streamer. A tuple becomes several arguments.
    pub fn send<T: Serialize + ?Sized>(&self, token: &str, event: &str, data: &T) {
        self.send_to(token.to_owned(), event, data);
    }

    /// Sends to the public profiles and dashboards that show a win/loss record.
    pub fn send_record<T: Serialize + ?Sized>(&self, twitch_id: &str, data: &T) {
        self.send_to(record_room(twitch_id), "update-wl", data);
    }

    pub fn count(&self) -> usize {
        self.0.of("/").map_or(0, |overlays| overlays.sockets().len())
    }

    fn send_to<T: Serialize + ?Sized>(&self, room: String, event: &str, data: &T) {
        // Nobody can be connected before the server runs.
        let Some(overlays) = self.0.of("/") else { return };
        // Never waits, because all sockets are in this process. Only fails for sockets that are
        // closing or have not read anything for long. They get the state on reconnect.
        let _ = overlays.to(room).emit(event, data).now_or_never();
    }
}

fn record_room(twitch_id: &str) -> String {
    format!("profile-wl:{twitch_id}")
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Overlay,
    /// The setup wizard, checking that an overlay is listening.
    Diagnostic,
    /// The dashboard, which may try out other periods.
    RecordPreview,
    /// A public profile page.
    Profile,
}

impl Kind {
    fn of(auth: &Value) -> Self {
        match auth["client"].as_str() {
            Some("setup-diagnostic") => Self::Diagnostic,
            Some("win-loss") => Self::RecordPreview,
            Some("profile-wl") => Self::Profile,
            _ => Self::Overlay,
        }
    }
}

#[derive(Debug)]
struct InvalidToken;

impl fmt::Display for InvalidToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Invalid token")
    }
}

pub fn router<S: Service>(service: Arc<S>, Server { io, routes }: Server) -> Router {
    let authenticate = {
        let service = Arc::clone(&service);
        move |socket: SocketRef, TryData(auth): TryData<Value>| {
            let service = Arc::clone(&service);
            async move {
                let auth = auth.unwrap_or_default();
                let client = authenticate(&*service, &auth).await.ok_or(InvalidToken)?;
                socket.extensions.insert(client);
                socket.extensions.insert(Kind::of(&auth));
                Ok::<_, InvalidToken>(())
            }
        }
    };
    let connect = move |socket: SocketRef| connected(Arc::clone(&service), socket);
    io.ns("/", connect.with(authenticate));

    let origins = ALLOWED_ORIGINS.map(HeaderValue::from_static);
    let cors = CorsLayer::new()
        .allow_origin(origins)
        .allow_methods([Method::GET, Method::POST])
        .allow_headers(AllowHeaders::mirror_request());
    routes.layer(cors)
}

async fn authenticate<S: Service>(service: &S, auth: &Value) -> Option<Client> {
    let fields = ["client", "token", "twitchId"].map(|key| auth.get(key));
    if fields.iter().flatten().any(|field| !field.is_string()) {
        return None;
    }
    let [_, token, twitch_id] = fields.map(|field| field.and_then(Value::as_str));
    // A Twitch ID is public, so it only opens the public record.
    let who = match twitch_id {
        Some(twitch_id) if Kind::of(auth) == Kind::Profile => Who::TwitchId(twitch_id),
        _ => Who::Token(token?),
    };
    service.find(who).await
}

async fn connected<S: Service>(service: Arc<S>, socket: SocketRef) {
    let client = socket.extensions.get::<Client>();
    let (Some(client), Some(kind)) = (client, socket.extensions.get::<Kind>()) else {
        return;
    };
    let Client { token, twitch_id } = client;
    match kind {
        Kind::Diagnostic => {
            // An empty list of arguments. `()` would arrive as one that is null.
            let _ = socket.to(token).emit("diagnostic-overlay-probe", &[(); 0]).await;
            let _ = socket.emit("diagnostic-ready", &json!({ "status": "ok" }));
        }
        Kind::RecordPreview | Kind::Profile => {
            socket.join(record_room(&twitch_id));
            let may_preview = kind == Kind::RecordPreview;
            socket.on("request-wl", move |TryData(request): TryData<Value>, ack: AckSender| {
                let (service, token) = (Arc::clone(&service), token.clone());
                async move {
                    let request = request.unwrap_or_default();
                    let answer = record(&*service, &token, &request, may_preview).await;
                    let _ = ack.send(&answer.unwrap_or_else(|error| json!({ "error": error })));
                }
            });
        }
        Kind::Overlay => {
            socket.join(token.clone());
            {
                let (service, token) = (Arc::clone(&service), token.clone());
                socket.on("diagnostic-heartbeat", move || {
                    service.overlay_seen(&token);
                    async {}
                });
            }
            service.overlay_seen(&token);
            service.overlay_connected(&token).await;
        }
    }
}

async fn record<S: Service>(
    service: &S,
    token: &str,
    request: &Value,
    may_preview: bool,
) -> Result<Value, &'static str> {
    let window = read_window(request)?;
    if window != Window::default() && !may_preview {
        return Err("Stats window overrides are only available in settings");
    }
    service.win_loss(token, window).await.ok_or("Unable to load win/loss record")
}

fn read_window(request: &Value) -> Result<Window, &'static str> {
    const INVALID: &str = "Invalid stats window";
    if !request.is_object() && !request.is_null() {
        return Err(INVALID);
    }
    let days = match request.get("statsDays") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(days) => {
            let days = days
                .as_f64()
                .filter(|days| days.fract() == 0.0 && (1.0..=MAX_STATS_DAYS).contains(days));
            Some(Some(days.ok_or(INVALID)? as u32))
        }
    };
    let start = match request.get("statsStartDate") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(start) => {
            let start = start.as_str().filter(|text| is_date(text));
            Some(Some(start.ok_or("Invalid stats start date")?.to_owned()))
        }
    };
    Ok(Window { days, start })
}

/// Exactly YYYY-MM-DD, and a day that exists.
fn is_date(text: &str) -> bool {
    text.parse::<Date>().is_ok_and(|date| date.to_string() == text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_cleared_period_from_a_missing_one() {
        assert_eq!(read_window(&Value::Null), Ok(Window::default()));
        let cleared = json!({ "statsDays": null, "statsStartDate": null });
        assert_eq!(read_window(&cleared), Ok(Window { days: Some(None), start: Some(None) }));
        let set = json!({ "statsDays": 30, "statsStartDate": "2026-08-21" });
        let start = Some(Some("2026-08-21".to_owned()));
        assert_eq!(read_window(&set), Ok(Window { days: Some(Some(30)), start }));
    }

    #[test]
    fn rejects_impossible_periods() {
        for days in [json!(0), json!(366), json!(1.5), json!("30")] {
            assert!(read_window(&json!({ "statsDays": days })).is_err());
        }
        for start in ["2026-02-30", "2026-2-3", "2026-08-21T00:00:00", ""] {
            assert!(read_window(&json!({ "statsStartDate": start })).is_err(), "{start}");
        }
        assert!(read_window(&json!([])).is_err());
    }
}
