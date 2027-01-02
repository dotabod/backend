//! The HTTP routes. Port of the Express half of `gsi-server.ts`.
//!
//! `data/http_replies.json` holds requests and their exact replies. Tests send them to this
//! server and to the Node one.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::io::Read;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN,
    ACCESS_CONTROL_REQUEST_HEADERS, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH,
    CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH, ORIGIN, TRANSFER_ENCODING, VARY,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::Router;
use base64::prelude::{Engine, BASE64_STANDARD_NO_PAD};
use dotabod_common::log;
use flate2::read::{GzDecoder, ZlibDecoder};
use futures_util::{stream, StreamExt};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use tokio::time::{sleep, timeout, Instant};

use crate::error::Error;
use crate::packet::Object;

/// Dota waits for a reply before starting its next timer, so holding the reply to discarded
/// packets slows those clients down. Stay under the 5 second timeout every shipped cfg uses.
pub const DISCARDED_REPLY_DELAY: Duration = Duration::from_secs(3);

pub const ALLOWED_ORIGINS: [&str; 5] = [
    "http://localhost:3000",
    "http://localhost:3001",
    "https://dotabod.com",
    "https://dev.dotabod.com",
    "https://tooltips.dotabod.com",
];

const BODY_LIMIT: usize = 1024 * 1024;
/// Node also gives up on a request that takes this long to arrive.
const BODY_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const FORM_FIELDS: usize = 1000;
const FORM_DEPTH: usize = 32;
/// Large enough for the dashboard to notice connections that are cut off after 16 KB.
const PAYLOAD_BYTES: usize = 64 * 1024;
const RESUBSCRIBE_EVERY: Duration = Duration::from_secs(5 * 60);

const JSON: &str = "application/json; charset=utf-8";
const OK: &str = r#"{"status":"ok"}"#;

/// The answer to a packet.
#[derive(Debug, PartialEq)]
pub struct Reply {
    pub body: &'static str,
    /// Whether to wait before answering.
    pub hold: bool,
}

pub trait Site: Send + Sync + 'static {
    fn packet(&self, packet: Object) -> impl Future<Output = Reply> + Send;

    /// The Twitch ID of a user, if they exist.
    fn twitch_id(&self, token: &str) -> impl Future<Output = Option<String>> + Send;

    /// Has the user's Twitch events subscribed again.
    fn resubscribe(&self, twitch_id: &str);

    /// What the Twitch extension shows during a match. `None` outside of one.
    fn tooltips(
        &self,
        twitch_id: &str,
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send;
}

struct Shared<S> {
    site: Arc<S>,
    payload: Bytes,
    resubscribed: Mutex<HashMap<String, Instant>>,
}

pub fn router<S: Site>(site: Arc<S>) -> Router {
    let shared = Shared { site, payload: payload(), resubscribed: Mutex::default() };
    Router::new().fallback(answer::<S>).with_state(Arc::new(shared))
}

async fn answer<S: Site>(State(shared): State<Arc<Shared<S>>>, request: Request) -> Response {
    let (head, body) = request.into_parts();
    let path = head.uri.path();
    let is_preflight = head.method == Method::OPTIONS;
    let mut response = if is_preflight {
        preflight(&head.headers)
    } else {
        shared.route(&head.method, path, &head.headers, body).await
    };
    let is_read = matches!(head.method, Method::GET | Method::HEAD);
    if is_read && response.status().is_success() && is_cached(&head.headers, response.headers()) {
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        // An empty body of known size would add a length, which Node leaves out here.
        *response.body_mut() = Body::from_stream(stream::empty::<Result<Bytes, Infallible>>());
        response.headers_mut().remove(CONTENT_TYPE);
        response.headers_mut().remove(CONTENT_LENGTH);
    }
    let vary = if is_preflight { "Origin, Access-Control-Request-Headers" } else { "Origin" };
    let headers = response.headers_mut();
    headers.insert(VARY, HeaderValue::from_static(vary));
    let origin = head.headers.get(ORIGIN);
    if let Some(origin) = origin.filter(|origin| ALLOWED_ORIGINS.iter().any(|one| origin == one)) {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
    }
    response
}

impl<S: Site> Shared<S> {
    async fn route(
        &self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
        body: Body,
    ) -> Response {
        let is_read = matches!(*method, Method::GET | Method::HEAD);
        let body = if *method == Method::POST {
            match timeout(BODY_TIMEOUT, read_body(headers, body)).await {
                Ok(Ok(body)) => body,
                Ok(Err(failure)) => return failure.reply(),
                Err(_) => return reply(StatusCode::REQUEST_TIMEOUT, JSON, ""),
            }
        } else {
            Object::new()
        };
        // Express ignores case and one trailing slash.
        let route = path.strip_suffix('/').unwrap_or(path).to_ascii_lowercase();
        match route.as_str() {
            "" if *method == Method::POST => {
                let Reply { body, hold } = self.site.packet(body).await;
                if hold {
                    sleep(DISCARDED_REPLY_DELAY).await;
                }
                reply(StatusCode::OK, JSON, body)
            }
            "" if is_read => tagged(reply(StatusCode::OK, JSON, OK), OK.as_bytes()),
            "/resubscribe" if *method == Method::POST => self.resubscribe(&body).await,
            "/diagnostics/payload" if is_read => {
                let content_type = "text/plain; charset=utf-8";
                let mut response = reply(StatusCode::OK, content_type, self.payload.clone());
                let no_store = HeaderValue::from_static("no-store");
                response.headers_mut().insert(CACHE_CONTROL, no_store);
                tagged(response, &self.payload)
            }
            _ => match route.strip_prefix("/tooltips/") {
                Some(id) if is_read && !id.is_empty() && !id.contains('/') => {
                    let is_id = id.bytes().all(|byte| byte.is_ascii_digit());
                    let tooltips = if is_id { self.site.tooltips(id).await } else { Ok(None) };
                    match tooltips {
                        Ok(Some(tooltips)) => json_reply(StatusCode::OK, &tooltips),
                        Ok(None) => json_reply(StatusCode::OK, &json!({ "status": "ok" })),
                        Err(error) => {
                            let fields = json!({ "error": error.to_string() });
                            log::error("[GSI] Tooltips failed", fields);
                            error_page(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
                        }
                    }
                }
                _ => not_found(method, path),
            },
        }
    }

    async fn resubscribe(&self, body: &Object) -> Response {
        let token = body.get("token").and_then(Value::as_str).filter(|token| !token.is_empty());
        let Some(token) = token else {
            return unknown_user();
        };
        let Some(twitch_id) = self.site.twitch_id(token).await.filter(|id| !id.is_empty()) else {
            return unknown_user();
        };
        let now = Instant::now();
        let wait = {
            let mut resubscribed = self.resubscribed.lock().unwrap_or_else(PoisonError::into_inner);
            resubscribed.retain(|_, at| now - *at < RESUBSCRIBE_EVERY);
            let last = resubscribed.get(token).map(|at| RESUBSCRIBE_EVERY - (now - *at));
            if last.is_none() {
                resubscribed.insert(token.to_owned(), now);
            }
            last
        };
        if let Some(wait) = wait {
            log::info("[GSI] Resubscribe request rate limited", json!({ "token": token }));
            let seconds = wait.as_millis().div_ceil(1000) as u64;
            let body = json!({ "retryAfter": seconds, "status": "too many requests" });
            return json_reply(StatusCode::TOO_MANY_REQUESTS, &body);
        }
        self.site.resubscribe(&twitch_id);
        json_reply(StatusCode::OK, &json!({ "status": "ok" }))
    }
}

fn unknown_user() -> Response {
    json_reply(StatusCode::NOT_FOUND, &json!({ "status": "not found" }))
}

/// Why a body could not be read.
#[derive(Debug, PartialEq)]
enum Failure {
    /// The parser's own message can repeat the packet, which holds the token.
    InvalidJson,
    Other(StatusCode, String),
}

impl Failure {
    fn new(status: StatusCode, reason: impl Into<String>) -> Self {
        Self::Other(status, reason.into())
    }

    fn too_large() -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, "request entity too large")
    }

    fn reply(self) -> Response {
        const INTRO: &str = "Body Parser failed to parse request -->";
        match self {
            Self::InvalidJson => {
                let body = json!({ "message": format!("{INTRO} invalid JSON") });
                reply(StatusCode::BAD_REQUEST, JSON, body.to_string())
            }
            Self::Other(status, reason) => {
                json_reply(status, &json!({ "message": format!("{INTRO} {reason}") }))
            }
        }
    }
}

/// Reads JSON and form fields like Express does. Anything else, including a list, is an empty
/// object.
async fn read_body(headers: &HeaderMap, body: Body) -> Result<Object, Failure> {
    let text = |name: HeaderName| headers.get(name).and_then(|value| value.to_str().ok());
    let length = text(CONTENT_LENGTH).and_then(|length| length.parse::<usize>().ok());
    if length.is_none() && !headers.contains_key(TRANSFER_ENCODING) {
        return Ok(Object::new());
    }
    let mut content_type = text(CONTENT_TYPE).unwrap_or_default().split(';').map(str::trim);
    let is_json = match content_type.next().unwrap_or_default().to_ascii_lowercase().as_str() {
        "application/json" => true,
        "application/x-www-form-urlencoded" => false,
        _ => return Ok(Object::new()),
    };
    let charset = content_type.find_map(|part| {
        let (name, value) = part.split_once('=')?;
        name.eq_ignore_ascii_case("charset").then(|| value.trim_matches('"').to_ascii_uppercase())
    });
    let unsupported = |what| Failure::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, what);
    if let Some(charset) = charset.filter(|charset| !matches!(charset.as_str(), "" | "UTF-8")) {
        return Err(unsupported(format!("unsupported charset \"{charset}\"")));
    }
    let encoding = text(CONTENT_ENCODING).unwrap_or("identity").to_ascii_lowercase();
    if !matches!(encoding.as_str(), "identity" | "gzip" | "deflate") {
        return Err(unsupported(format!("unsupported content encoding \"{encoding}\"")));
    }
    if length.is_some_and(|length| length > BODY_LIMIT) {
        // The client only looks for a reply once it has sent everything.
        let mut rest = body.into_data_stream();
        while let Some(Ok(_)) = rest.next().await {}
        return Err(Failure::too_large());
    }
    let sent = to_bytes(body, BODY_LIMIT).await.map_err(|_| Failure::too_large())?;
    let sent = match encoding.as_str() {
        "gzip" => unpack(GzDecoder::new(&sent[..]))?,
        "deflate" => unpack(ZlibDecoder::new(&sent[..]))?,
        _ => sent,
    };
    if sent.is_empty() {
        return Ok(Object::new());
    }
    if is_json {
        parse_json(&sent)
    } else {
        parse_form(&sent)
    }
}

fn unpack(packed: impl Read) -> Result<Bytes, Failure> {
    let mut content = Vec::new();
    let read = packed.take(BODY_LIMIT as u64 + 1).read_to_end(&mut content);
    match read {
        Err(error) => Err(Failure::new(StatusCode::BAD_REQUEST, error.to_string())),
        Ok(length) if length > BODY_LIMIT => Err(Failure::too_large()),
        Ok(_) => Ok(content.into()),
    }
}

/// Dota can cut a player name in the middle of a character, so invalid UTF-8 is replaced
/// instead of rejected.
fn parse_json(body: &[u8]) -> Result<Object, Failure> {
    let text = String::from_utf8_lossy(body);
    match serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(Value::Array(_)) => Ok(Object::new()),
        _ => Err(Failure::InvalidJson),
    }
}

/// Fields such as `auth[token]=a` are nested, and repeated ones become a list.
fn parse_form(body: &[u8]) -> Result<Object, Failure> {
    if body.iter().filter(|byte| **byte == b'&').count() >= FORM_FIELDS {
        return Err(Failure::new(StatusCode::PAYLOAD_TOO_LARGE, "too many parameters"));
    }
    let mut form = Object::new();
    for (name, value) in form_urlencoded::parse(body) {
        let mut parts = name.split('[').map(|part| part.strip_suffix(']').unwrap_or(part));
        let mut key = parts.next().unwrap_or_default().to_owned();
        let mut object = &mut form;
        for (depth, part) in parts.enumerate() {
            if depth >= FORM_DEPTH {
                return Err(Failure::new(StatusCode::BAD_REQUEST, "The input exceeded the depth"));
            }
            if part.is_empty() {
                break;
            }
            let child = object.entry(key).or_insert_with(|| json!({}));
            if !child.is_object() {
                *child = json!({});
            }
            object = child.as_object_mut().expect("an object, as just made sure");
            key = part.to_owned();
        }
        let value = Value::String(value.into_owned());
        match object.get_mut(&key) {
            None if name.ends_with("[]") => drop(object.insert(key, json!([value]))),
            None => drop(object.insert(key, value)),
            Some(Value::Array(values)) => values.push(value),
            Some(first) => *first = json!([first.take(), value]),
        }
    }
    Ok(form)
}

fn reply(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Response {
    let body = body.into();
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    response.headers_mut().insert(CONTENT_LENGTH, length.into());
    response
}

fn json_reply(status: StatusCode, body: &Value) -> Response {
    let body = Bytes::from(body.to_string());
    tagged(reply(status, JSON, body.clone()), &body)
}

fn tagged(mut response: Response, body: &[u8]) -> Response {
    let digest = BASE64_STANDARD_NO_PAD.encode(Sha1::digest(body));
    let tag = HeaderValue::try_from(format!("W/\"{:x}-{digest}\"", body.len()));
    response.headers_mut().insert(ETAG, tag.expect("only ASCII"));
    response
}

fn is_cached(request: &HeaderMap, response: &HeaderMap) -> bool {
    let text = |headers: &HeaderMap, name: HeaderName| {
        headers.get(name).and_then(|value| value.to_str().ok()).map(str::to_owned)
    };
    if text(request, CACHE_CONTROL).is_some_and(|control| control.contains("no-cache")) {
        return false;
    }
    let (Some(known), Some(tag)) = (text(request, IF_NONE_MATCH), text(response, ETAG)) else {
        return false;
    };
    let strong = |tag: &str| tag.trim().trim_start_matches("W/").to_owned();
    known.trim() == "*" || known.split(',').any(|one| strong(one) == strong(&tag))
}

fn preflight(request: &HeaderMap) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    let headers = response.headers_mut();
    let methods = HeaderValue::from_static("GET,HEAD,PUT,PATCH,POST,DELETE");
    headers.insert(ACCESS_CONTROL_ALLOW_METHODS, methods);
    if let Some(wanted) = request.get(ACCESS_CONTROL_REQUEST_HEADERS) {
        headers.insert(ACCESS_CONTROL_ALLOW_HEADERS, wanted.clone());
    }
    headers.insert(CONTENT_LENGTH, HeaderValue::from_static("0"));
    response
}

fn not_found(method: &Method, path: &str) -> Response {
    let mut safe = String::with_capacity(path.len());
    for character in path.chars() {
        match character {
            '&' => safe.push_str("&amp;"),
            '\'' => safe.push_str("&#39;"),
            '"' => safe.push_str("%22"),
            '<' => safe.push_str("%3C"),
            '>' => safe.push_str("%3E"),
            other => safe.push(other),
        }
    }
    error_page(StatusCode::NOT_FOUND, &format!("Cannot {method} {safe}"))
}

fn error_page(status: StatusCode, text: &str) -> Response {
    let page = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
        <title>Error</title>\n</head>\n<body>\n<pre>{text}</pre>\n</body>\n</html>\n"
    );
    let mut response = reply(status, "text/html; charset=utf-8", page);
    let headers = response.headers_mut();
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

/// Noise that a proxy cannot compress. Always the same, so it can be cached and compared.
fn payload() -> Bytes {
    let mut state = 0x1a2b_3c4d_u32;
    let noise = std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as u8
    });
    noise.take(PAYLOAD_BYTES).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::HOST;
    use flate2::Compression;
    use std::io;
    use tower::ServiceExt;

    /// Knows the user `known`, and repeats packets that ask for it.
    #[derive(Default)]
    struct Fake(Mutex<Vec<String>>);

    impl Site for Fake {
        async fn packet(&self, packet: Object) -> Reply {
            self.0.lock().unwrap().push(Value::Object(packet).to_string());
            Reply { body: OK, hold: false }
        }

        async fn twitch_id(&self, token: &str) -> Option<String> {
            (token == "known").then(|| "7".to_owned())
        }

        fn resubscribe(&self, twitch_id: &str) {
            self.0.lock().unwrap().push(format!("resubscribe {twitch_id}"));
        }

        async fn tooltips(&self, twitch_id: &str) -> Result<Option<Value>, Error> {
            if twitch_id == "500" {
                return Err(Error::Redis(io::Error::from(io::ErrorKind::NotConnected).into()));
            }
            Ok((twitch_id == "7").then(|| json!({ "hero": 26 })))
        }
    }

    fn request(method: &str, path: &str, headers: &Value, body: impl Into<Bytes>) -> Request {
        let body = body.into();
        let mut request = Request::builder().method(method).uri(path).header(HOST, "localhost");
        for (name, value) in headers.as_object().into_iter().flatten() {
            request = request.header(name, value.as_str().unwrap());
        }
        if method == "POST" && headers["transfer-encoding"].is_null() {
            request = request.header(CONTENT_LENGTH, body.len());
        }
        request.body(Body::from(body)).unwrap()
    }

    async fn post(headers: Value, body: impl Into<Bytes>) -> (u16, Vec<String>) {
        let site = Arc::new(Fake::default());
        let request = request("POST", "/", &headers, body);
        let response = router(Arc::clone(&site)).oneshot(request).await.unwrap();
        let seen = std::mem::take(&mut *site.0.lock().unwrap());
        (response.status().as_u16(), seen)
    }

    #[tokio::test]
    async fn replies_exactly_like_the_node_service() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../data/http_replies.json")).unwrap();
        let app = router(Arc::new(Fake::default()));
        for case in cases {
            let name = &case["name"];
            let body = match (&case["base64"], case["body"].as_str().unwrap_or_default()) {
                (Value::String(packed), _) => {
                    base64::prelude::BASE64_STANDARD.decode(packed).unwrap()
                }
                (_, text) => text.repeat(case["times"].as_u64().unwrap_or(1) as usize).into(),
            };
            let (method, path) = (case["method"].as_str().unwrap(), case["path"].as_str().unwrap());
            let request = request(method, path, &case["headers"], body);
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(json!(response.status().as_u16()), case["status"], "{name}");
            let headers: Object = response
                .headers()
                .iter()
                .map(|(name, value)| (name.to_string(), json!(value.to_str().unwrap())))
                .collect();
            assert_eq!(Value::Object(headers), case["reply"], "{name}");
            let body = to_bytes(response.into_body(), BODY_LIMIT).await.unwrap();
            if let Some(expected) = case["text"].as_str() {
                assert_eq!(String::from_utf8_lossy(&body), expected, "{name}");
            }
        }
    }

    #[tokio::test]
    async fn reads_what_express_reads() {
        let mut gzip = Vec::new();
        let packed = &br#"{"a":1}"#[..];
        flate2::read::GzEncoder::new(packed, Compression::fast()).read_to_end(&mut gzip).unwrap();
        let form = "application/x-www-form-urlencoded";
        for (headers, body, expected) in [
            (json!({ "content-type": "application/json" }), &br#"{"a":1}"#[..], r#"{"a":1}"#),
            (
                json!({ "content-type": "application/json; charset=utf-8" }),
                br#"{"a":1}"#,
                r#"{"a":1}"#,
            ),
            (json!({ "content-type": "application/json" }), b"", "{}"),
            (json!({ "content-type": "application/json" }), b"[]", "{}"),
            (json!({ "content-type": "text/plain" }), br#"{"a":1}"#, "{}"),
            (json!({}), br#"{"a":1}"#, "{}"),
            (
                json!({ "content-type": "application/json", "content-encoding": "gzip" }),
                &gzip,
                r#"{"a":1}"#,
            ),
            (
                json!({ "content-type": "application/json", "transfer-encoding": "chunked" }),
                br#"{"a":1}"#,
                r#"{"a":1}"#,
            ),
            (
                json!({ "content-type": form }),
                b"auth[token]=a+b%20c&x=1&x=2&y[]=3&e=",
                r#"{"auth":{"token":"a b c"},"x":["1","2"],"y":["3"],"e":""}"#,
            ),
        ] {
            assert_eq!(post(headers, body.to_vec()).await, (200, vec![expected.to_owned()]));
        }
    }

    #[tokio::test]
    async fn accepts_a_byte_order_mark_and_a_cut_off_character() {
        let mut body = "\u{feff}{\"name\":\"Б".to_owned().into_bytes();
        body.pop();
        body.extend_from_slice(b"\"}");
        let (_, seen) = post(json!({ "content-type": "application/json" }), body).await;
        assert_eq!(seen, ["{\"name\":\"\u{fffd}\"}"]);
    }

    #[tokio::test]
    async fn rejects_bad_json_without_repeating_it() {
        for body in ["null", "42", "\"test\"", r#"{"auth":{"token":"private"}"#] {
            let request =
                request("POST", "/", &json!({ "content-type": "application/json" }), body);
            let response = router(Arc::new(Fake::default())).oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let reply = to_bytes(response.into_body(), BODY_LIMIT).await.unwrap();
            let expected = r#"{"message":"Body Parser failed to parse request --> invalid JSON"}"#;
            assert_eq!(reply, expected);
        }
    }

    #[tokio::test]
    async fn accepts_a_body_at_the_limit() {
        let body = "{}".to_owned() + &" ".repeat(BODY_LIMIT - 2);
        let json = json!({ "content-type": "application/json" });
        assert_eq!(post(json.clone(), body.clone()).await.0, 200);
        assert_eq!(post(json, body + " ").await.0, 413);
        let chunked = json!({ "content-type": "application/json", "transfer-encoding": "chunked" });
        assert_eq!(post(chunked, " ".repeat(BODY_LIMIT + 1)).await.0, 413);
    }

    #[tokio::test(start_paused = true)]
    async fn allows_a_new_subscription_every_five_minutes() {
        let site = Arc::new(Fake::default());
        let app = router(Arc::clone(&site));
        let ask = || async {
            let json = json!({ "content-type": "application/json" });
            let request = request("POST", "/resubscribe", &json, r#"{"token":"known"}"#);
            let response = app.clone().oneshot(request).await.unwrap();
            let body = to_bytes(response.into_body(), BODY_LIMIT).await.unwrap();
            String::from_utf8(body.to_vec()).unwrap()
        };
        assert_eq!(ask().await, OK);
        tokio::time::advance(Duration::from_millis(100_500)).await;
        assert_eq!(ask().await, r#"{"retryAfter":200,"status":"too many requests"}"#);
        tokio::time::advance(Duration::from_millis(199_500)).await;
        assert_eq!(ask().await, OK);
        assert_eq!(*site.0.lock().unwrap(), ["resubscribe 7", "resubscribe 7"]);
    }

    #[tokio::test]
    async fn answers_a_failed_lookup_with_an_error() {
        let request = request("GET", "/tooltips/500", &Value::Null, "");
        let response = router(Arc::new(Fake::default())).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn sends_tooltips_during_a_match() {
        for (id, expected) in [("7", r#"{"hero":26}"#), ("8", OK), ("name", OK)] {
            let request = request("GET", &format!("/tooltips/{id}"), &Value::Null, "");
            let response = router(Arc::new(Fake::default())).oneshot(request).await.unwrap();
            let body = to_bytes(response.into_body(), BODY_LIMIT).await.unwrap();
            assert_eq!(body, expected);
        }
    }
}
