//! Receives GSI packets over HTTP. Port of `gsi-ingress.ts` and `validate-token.ts`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_TYPE, ORIGIN, VARY};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use serde_json::Value;

use crate::changes::{Event, EventIndex};
use crate::packet::{get, Object};
use crate::session::Session;

pub const BODY_LIMIT: usize = 1024 * 1024;
/// Dota waits for a reply before starting its next timer, so holding the reply to discarded
/// packets slows those clients down. Stay under the 5 second timeout every shipped cfg uses.
pub const DISCARDED_REPLY_DELAY: Duration = Duration::from_secs(3);

/// Unknown and banned users.
const INVALID_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// A failed lookup says nothing about the token, so try again soon.
const UNAVAILABLE_FOR: Duration = Duration::from_secs(5 * 60);

pub const ALLOWED_ORIGINS: [&str; 5] = [
    "http://localhost:3000",
    "http://localhost:3001",
    "https://dotabod.com",
    "https://dev.dotabod.com",
    "https://tooltips.dotabod.com",
];

const OK: &str = r#"{"status":"ok"}"#;
const OFFLINE: &str = r#"{"error":"Stream offline"}"#;
const INVALID: &str = r#"{"error":"Invalid token, skipping auth check"}"#;
const MISSING: &str = r#"{"error":"Invalid request! No token provided."}"#;
const PENDING: &str = r#"{"error":"Still validating token, skipping requests until auth"}"#;
const MALFORMED: &str = r#"{"message":"Body Parser failed to parse request --> invalid JSON"}"#;

pub enum Lookup {
    Found { online: bool },
    Invalid,
    Unavailable,
}

/// What the service does with a live packet. Changes arrive before the packet itself.
pub trait Handler: Send + Sync + 'static {
    /// Called for the first packet of a token.
    fn load(&self, token: &str) -> impl Future<Output = Lookup> + Send;
    fn change(&self, token: &str, event: &Event<'_>);
    fn packet(&self, token: &str, packet: &Arc<Object>);
}

pub struct Gateway<H> {
    pub handler: H,
    index: EventIndex,
    invalid_until: Mutex<HashMap<String, Instant>>,
    is_dev: bool,
    loading: Mutex<HashSet<String>>,
    sessions: Mutex<HashMap<String, Session>>,
}

/// Ends the lookup even if the client disconnects while it runs.
struct Loading<'a> {
    loading: &'a Mutex<HashSet<String>>,
    token: &'a str,
}

impl Drop for Loading<'_> {
    fn drop(&mut self) {
        self.loading.lock().unwrap_or_else(PoisonError::into_inner).remove(self.token);
    }
}

impl<H: Handler> Gateway<H> {
    pub fn new(handler: H, index: EventIndex, is_dev: bool) -> Self {
        Self {
            handler,
            index,
            invalid_until: Mutex::default(),
            is_dev,
            loading: Mutex::default(),
            sessions: Mutex::default(),
        }
    }

    pub fn sessions(&self) -> MutexGuard<'_, HashMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn block(&self, token: &str, duration: Duration) {
        self.invalid_until().insert(token.to_owned(), Instant::now() + duration);
    }

    fn invalid_until(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.invalid_until.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_blocked(&self, token: &str, now: Instant) -> bool {
        let mut invalid_until = self.invalid_until();
        match invalid_until.get(token) {
            Some(until) if now < *until => true,
            Some(_) => {
                invalid_until.remove(token);
                false
            }
            None => false,
        }
    }

    /// Makes sure the token has a session. Otherwise returns the reply, like `accept`.
    async fn find_session(&self, token: &str) -> Result<(), (&'static str, bool)> {
        if self.sessions().contains_key(token) {
            return Ok(());
        }
        let is_first = {
            let mut loading = self.loading.lock().unwrap_or_else(PoisonError::into_inner);
            loading.insert(token.to_owned())
        };
        if !is_first {
            return Err((PENDING, false));
        }
        let _loading = Loading { loading: &self.loading, token };
        let blocked_for = match self.handler.load(token).await {
            Lookup::Found { online } => {
                self.sessions().entry(token.to_owned()).or_insert_with(|| Session::new(online));
                return Ok(());
            }
            Lookup::Invalid => INVALID_FOR,
            Lookup::Unavailable => UNAVAILABLE_FOR,
        };
        self.block(token, blocked_for);
        Err((INVALID, true))
    }

    /// Returns the reply body, and whether to hold it back.
    async fn accept(&self, packet: Object) -> (&'static str, bool) {
        let token = match get(&packet, &["auth", "token"]) {
            None | Some(Value::Null) => return (INVALID, true),
            Some(Value::Number(number)) if number.as_f64() == Some(0.0) => return (INVALID, true),
            Some(Value::String(token)) if token.is_empty() => return (INVALID, true),
            Some(Value::String(token)) => token.clone(),
            Some(_) => return (MISSING, false),
        };
        if self.is_blocked(&token, Instant::now()) {
            return (INVALID, true);
        }
        if let Err(reply) = self.find_session(&token).await {
            return reply;
        }
        let tick = {
            let mut sessions = self.sessions();
            // Removed since the lookup, for example by a ban.
            let Some(session) = sessions.get_mut(&token) else {
                return (INVALID, true);
            };
            session.receive(packet, Instant::now(), self.is_dev)
        };
        let Some(tick) = tick else {
            return (OFFLINE, true);
        };
        for event in tick.events(&self.index) {
            self.handler.change(&token, &event);
        }
        self.handler.packet(&token, &tick.packet);
        (OK, false)
    }
}

pub fn router<H: Handler>(gateway: Arc<Gateway<H>>) -> Router {
    Router::new()
        .route("/", post(receive::<H>).get(health))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(gateway)
}

async fn health(headers: HeaderMap) -> Response {
    reply(StatusCode::OK, OK, &headers)
}

async fn receive<H: Handler>(
    State(gateway): State<Arc<Gateway<H>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(packet) = parse(&body) else {
        return reply(StatusCode::BAD_REQUEST, MALFORMED, &headers);
    };
    // The reply can wait for seconds. Free the raw packet first.
    drop(body);
    let (message, hold) = gateway.accept(packet).await;
    if hold {
        tokio::time::sleep(DISCARDED_REPLY_DELAY).await;
    }
    reply(StatusCode::OK, message, &headers)
}

/// Dota can cut a player name in the middle of a character, so invalid UTF-8 is replaced
/// instead of rejected.
fn parse(body: &[u8]) -> Option<Object> {
    let text = String::from_utf8_lossy(body);
    match serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)) {
        Ok(Value::Object(packet)) => Some(packet),
        // Valid JSON without a token, which is answered as such.
        Ok(Value::Array(_)) => Some(Object::new()),
        _ => None,
    }
}

fn reply(status: StatusCode, message: &'static str, request: &HeaderMap) -> Response {
    let mut response = Response::new(Body::from(message));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = request.get(ORIGIN) {
        if ALLOWED_ORIGINS.iter().any(|allowed| origin == allowed) {
            headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::Request;
    use tower::ServiceExt;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    impl Handler for Recorder {
        async fn load(&self, token: &str) -> Lookup {
            self.0.lock().unwrap().push(format!("{token} load"));
            tokio::time::sleep(Duration::from_secs(1)).await;
            match token {
                "new" => Lookup::Found { online: true },
                "down" => Lookup::Unavailable,
                _ => Lookup::Invalid,
            }
        }

        fn change(&self, token: &str, event: &Event<'_>) {
            self.0.lock().unwrap().push(format!("{token} {} {}", event.name, event.data));
        }

        fn packet(&self, token: &str, packet: &Arc<Object>) {
            let name = get(packet, &["hero", "name"]).unwrap_or(&Value::Null);
            self.0.lock().unwrap().push(format!("{token} packet {name}"));
        }
    }

    fn gateway() -> Arc<Gateway<Recorder>> {
        let index = EventIndex::new(["hero:alive"]);
        let gateway = Gateway::new(Recorder::default(), index, false);
        gateway.sessions().insert("live".to_owned(), Session::new(true));
        gateway.sessions().insert("offline".to_owned(), Session::new(false));
        gateway.block("banned", Duration::from_secs(60));
        Arc::new(gateway)
    }

    async fn send(gateway: &Arc<Gateway<Recorder>>, body: impl Into<Body>) -> (u16, String) {
        let request = Request::post("/").body(body.into()).unwrap();
        let response = router(Arc::clone(gateway)).oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), BODY_LIMIT).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test(start_paused = true)]
    async fn dispatches_changes_before_the_packet() {
        let gateway = gateway();
        let body = r#"{"auth":{"token":"live"},"hero":{"alive":true,"name":"Борис"},
            "previously":{"hero":{"alive":false}}}"#;
        let started = tokio::time::Instant::now();
        assert_eq!(send(&gateway, body).await, (200, OK.to_owned()));
        assert!(started.elapsed() < Duration::from_secs(1));
        let seen = gateway.handler.0.lock().unwrap();
        assert_eq!(*seen, ["live hero:alive true", "live packet \"Борис\""]);
    }

    #[tokio::test(start_paused = true)]
    async fn holds_the_reply_to_discarded_packets() {
        for (body, expected) in [
            (r#"{"auth":{"token":"offline"}}"#, OFFLINE),
            (r#"{"auth":{"token":"banned"}}"#, INVALID),
            (r#"{"auth":{"token":""}}"#, INVALID),
            ("{}", INVALID),
            ("[]", INVALID),
        ] {
            let started = tokio::time::Instant::now();
            assert_eq!(send(&gateway(), body).await, (200, expected.to_owned()));
            assert!(started.elapsed() >= DISCARDED_REPLY_DELAY, "{body}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn looks_a_new_token_up_once() {
        let gateway = gateway();
        let body = r#"{"auth":{"token":"new"}}"#;
        let (first, second) = tokio::join!(send(&gateway, body), send(&gateway, body));
        assert_eq!((first.1.as_str(), second.1.as_str()), (OK, PENDING));
        assert_eq!(send(&gateway, body).await.1, OK);
        let seen = gateway.handler.0.lock().unwrap();
        assert_eq!(*seen, ["new load", "new packet null", "new packet null"]);
    }

    #[tokio::test(start_paused = true)]
    async fn blocks_a_token_that_was_not_found() {
        for token in ["unknown", "down"] {
            let gateway = gateway();
            let body = format!(r#"{{"auth":{{"token":"{token}"}}}}"#);
            for _ in 0..2 {
                assert_eq!(send(&gateway, body.clone()).await.1, INVALID);
            }
            assert_eq!(gateway.handler.0.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn recovers_from_a_client_that_leaves_during_the_lookup() {
        let gateway = gateway();
        let body = r#"{"auth":{"token":"new"}}"#;
        let limit = Duration::from_millis(500);
        assert!(tokio::time::timeout(limit, send(&gateway, body)).await.is_err());
        assert_eq!(send(&gateway, body).await.1, OK);
    }

    #[tokio::test]
    async fn rejects_bad_json_without_repeating_it() {
        for body in ["null", "42", "\"test\"", r#"{"auth":{"token":"private"}"#] {
            assert_eq!(send(&gateway(), body).await, (400, MALFORMED.to_owned()));
        }
    }

    #[tokio::test]
    async fn accepts_a_byte_order_mark_and_a_cut_off_character() {
        let mut body = "\u{feff}{\"auth\":{\"token\":\"live\"},\"hero\":{\"name\":\"".to_owned();
        body.push('Б');
        let mut bytes = body.into_bytes();
        bytes.pop();
        bytes.extend_from_slice(b"\"}}");
        let gateway = gateway();
        assert_eq!(send(&gateway, bytes).await, (200, OK.to_owned()));
        assert_eq!(*gateway.handler.0.lock().unwrap(), ["live packet \"\u{fffd}\""]);
    }

    #[tokio::test]
    async fn enforces_the_size_limit() {
        let packet = r#"{"auth":{"token":"live"}}"#;
        let body = packet.to_owned() + &" ".repeat(BODY_LIMIT - packet.len());
        assert_eq!(send(&gateway(), body.clone()).await.0, 200);
        assert_eq!(send(&gateway(), body + " ").await.0, 413);
    }

    #[tokio::test]
    async fn allows_known_browser_origins_only() {
        for (origin, allowed) in [("https://dotabod.com", true), ("https://example.com", false)] {
            let request = Request::get("/").header(ORIGIN, origin).body(Body::empty()).unwrap();
            let response = router(gateway()).oneshot(request).await.unwrap();
            assert_eq!(response.headers().contains_key(ACCESS_CONTROL_ALLOW_ORIGIN), allowed);
        }
    }
}
