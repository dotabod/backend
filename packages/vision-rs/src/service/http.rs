//! The routes of `api_server.py`, answered as Flask and Werkzeug answer them.

use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{
    HeaderName, HeaderValue, ACCEPT_RANGES, ALLOW, CACHE_CONTROL, CONTENT_DISPOSITION,
    CONTENT_RANGE, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, HOST, LAST_MODIFIED, LOCATION,
    PRAGMA, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, Method, Response, StatusCode};
use axum::Router;
use futures_util::stream;
use jiff::civil::DateTime;
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{json, Value};

use super::app::{App, LOG};
use super::conditional::{self, Outcome};
use super::json::{dumps, http_date, isoformat, truthy};
use super::params::{extract_clip_id, python_int, urlparse, Query};
use super::requests::{with_host, ClipRequest, StreamRequest};
use super::twitch;

type Reply = Response<Body>;

const HTML: &str = "text/html; charset=utf-8";
const METHODS: &str = "HEAD, OPTIONS, GET";
const LOOKUPS_OF_THE_CANARY: u32 = 2;
/// Linux counts CPU time in hundredths of a second.
const TICKS_PER_SECOND: f64 = 100.0;
/// What Werkzeug leaves as it is in the path of a redirect.
const ESCAPED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b':')
    .remove(b';')
    .remove(b'=')
    .remove(b'@')
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// What the routes read of a request.
struct Call {
    method: Method,
    /// Decoded, with one leading slash.
    path: String,
    raw_query: String,
    query: Query,
    headers: HeaderMap,
    host: String,
    key: Option<Vec<u8>>,
    remote: String,
}

impl Call {
    /// `request.host_url` without its last slash.
    fn host_url(&self) -> String {
        format!("http://{}", self.host)
    }
}

enum Route<'a> {
    Health,
    Canary,
    QueueDebug,
    QueueStatus(&'a str),
    Image(&'a str),
    Detect,
    DetectInGame,
    DetectDraft,
    DetectStream,
    Metrics,
    Match(&'a str),
}

fn route(path: &str) -> Option<Route<'_>> {
    let segment = |prefix| {
        path.strip_prefix(prefix).filter(|rest: &&str| !rest.is_empty() && !rest.contains('/'))
    };
    Some(match path {
        "/health" => Route::Health,
        "/health/twitch_gql" => Route::Canary,
        "/queue/debug" => Route::QueueDebug,
        "/detect" => Route::Detect,
        "/detect_in_game" => Route::DetectInGame,
        "/detect_draft" => Route::DetectDraft,
        "/detect-stream" => Route::DetectStream,
        "/metrics" => Route::Metrics,
        _ => {
            if let Some(id) = segment("/queue/status/") {
                Route::QueueStatus(id)
            } else if let Some(name) = segment("/images/") {
                Route::Image(name)
            } else {
                Route::Match(segment("/match/")?)
            }
        }
    })
}

fn reply(status: StatusCode, content_type: &str, body: impl Into<Body>) -> Reply {
    let mut response = Response::new(body.into());
    *response.status_mut() = status;
    set(&mut response, CONTENT_TYPE, content_type);
    response
}

fn set(response: &mut Reply, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
}

/// `jsonify`
fn json_reply(status: StatusCode, value: &Value) -> Reply {
    reply(status, "application/json", format!("{}\n", dumps(value)))
}

fn ok(value: &Value) -> Reply {
    json_reply(StatusCode::OK, value)
}

fn refused(status: StatusCode, error: &str) -> Reply {
    json_reply(status, &json!({ "error": error }))
}

fn bad_request(error: &str) -> Reply {
    refused(StatusCode::BAD_REQUEST, error)
}

/// The pages of Werkzeug.
fn page(status: StatusCode, text: &str) -> Reply {
    let code = status.as_u16();
    let name = status.canonical_reason().unwrap_or_default();
    let body = format!(
        "<!doctype html>\n<html lang=en>\n<title>{code} {name}</title>\n<h1>{name}</h1>\n\
         <p>{text}</p>\n"
    );
    reply(status, HTML, body)
}

fn not_found() -> Reply {
    page(
        StatusCode::NOT_FOUND,
        "The requested URL was not found on the server. If you entered the URL manually please \
         check your spelling and try again.",
    )
}

fn not_allowed() -> Reply {
    let mut response =
        page(StatusCode::METHOD_NOT_ALLOWED, "The method is not allowed for the requested URL.");
    set(&mut response, ALLOW, METHODS);
    response
}

fn internal_error() -> Reply {
    page(
        StatusCode::INTERNAL_SERVER_ERROR,
        "The server encountered an internal error and was unable to complete your request. \
         Either the server is overloaded or there is an error in the application.",
    )
}

/// The reply of a route that caught an error. Python adds its traceback when `debug` is set.
fn failed(title: &str, error: &str, debug: bool) -> Reply {
    LOG.error(format!("{title}: {error}"));
    let trace = debug.then_some(error);
    json_reply(
        StatusCode::INTERNAL_SERVER_ERROR,
        &json!({ "error": title, "message": error, "trace": trace }),
    )
}

/// Werkzeug sends a path with doubled slashes to the one without them.
fn redirect(call: &Call, path: &str) -> Reply {
    let mut url = format!("{}{}", call.host_url(), utf8_percent_encode(path, ESCAPED));
    if !call.raw_query.is_empty() {
        url.push('?');
        url.push_str(&call.raw_query);
    }
    let shown = url
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;");
    let body = format!(
        "<!doctype html>\n<html lang=en>\n<title>Redirecting...</title>\n<h1>Redirecting...</h1>\n\
         <p>You should be redirected automatically to the target URL: <a href=\"{shown}\">{shown}\
         </a>. If not, click the link.\n"
    );
    let mut response = reply(StatusCode::PERMANENT_REDIRECT, HTML, body);
    set(&mut response, LOCATION, &url);
    response
}

fn merge_slashes(path: &str) -> String {
    let mut merged = String::with_capacity(path.len());
    for character in path.chars() {
        if character != '/' || !merged.ends_with('/') {
            merged.push(character);
        }
    }
    merged
}

fn image(app: &App, name: &str, headers: &HeaderMap) -> Reply {
    if name.contains(['/', '\\']) || name.contains("..") {
        LOG.warning(format!("Attempted path traversal with invalid characters: {name}"));
        return bad_request("Invalid filename");
    }
    let extension = name.rsplit_once('.').map(|(_, extension)| extension.to_lowercase());
    if !matches!(extension.as_deref(), Some("jpg" | "jpeg" | "png")) {
        LOG.warning(format!("Invalid file extension requested: {name}"));
        return bad_request("Invalid file type");
    }
    let folder = app.workshop.frames();
    let path = folder.join(name);
    if !path.is_file() {
        LOG.warning(format!("Image not found or is not a file: {name}"));
        return refused(StatusCode::NOT_FOUND, "Image not found");
    }
    let inside =
        path.canonicalize().and_then(|target| Ok(target.starts_with(folder.canonicalize()?)));
    if !inside.unwrap_or(false) {
        LOG.warning(format!("Attempted symlink attack: {name}"));
        return refused(StatusCode::FORBIDDEN, "Access denied");
    }
    file(&path, name, headers).unwrap_or_else(|error| {
        LOG.error(format!("Error serving image {name}: {error}"));
        refused(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    })
}

/// `send_file`, with the headers that the image route adds.
fn file(path: &Path, name: &str, headers: &HeaderMap) -> std::io::Result<Reply> {
    let path = std::path::absolute(path)?;
    let metadata = std::fs::metadata(&path)?;
    let bytes = std::fs::read(&path)?;
    let tag = conditional::entity_tag(&path, &metadata);
    let length = bytes.len() as u64;
    let suffix = Path::new(name).extension().and_then(|suffix| suffix.to_str());
    let content_type = format!("image/{}", suffix.unwrap_or_default());
    let mut response = match conditional::outcome(headers, &tag, metadata.mtime(), length) {
        Outcome::Whole => reply(StatusCode::OK, &content_type, bytes),
        Outcome::PreconditionFailed => reply(StatusCode::PRECONDITION_FAILED, &content_type, bytes),
        Outcome::Part(range) => {
            let part = bytes[range.start as usize..range.end as usize].to_vec();
            let mut response = reply(StatusCode::PARTIAL_CONTENT, &content_type, part);
            let content = format!("bytes {}-{}/{length}", range.start, range.end - 1);
            set(&mut response, CONTENT_RANGE, &content);
            response
        }
        Outcome::NotModified => {
            // A body of unknown length, or axum would say `Content-Length: 0` to a `HEAD`.
            let nothing = stream::empty::<Result<Vec<u8>, std::io::Error>>();
            let mut response = Response::new(Body::from_stream(nothing));
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            response
        }
        // Python answers 500 here, because its route catches the error that says 416.
        Outcome::Unsatisfiable => {
            let status = StatusCode::RANGE_NOT_SATISFIABLE;
            let mut response = page(status, "The server cannot provide the requested range.");
            set(&mut response, CONTENT_RANGE, &format!("bytes */{length}"));
            return Ok(response);
        }
    };
    if response.status() != StatusCode::NOT_MODIFIED {
        let modified = jiff::Timestamp::from_second(metadata.mtime()).unwrap_or_default();
        let modified = modified.to_zoned(jiff::tz::TimeZone::UTC).datetime();
        set(&mut response, LAST_MODIFIED, &http_date(modified));
    }
    set(&mut response, CONTENT_DISPOSITION, &conditional::disposition(name));
    set(&mut response, ETAG, &format!("\"{tag}\""));
    set(&mut response, ACCEPT_RANGES, "bytes");
    set(&mut response, CONTENT_SECURITY_POLICY, "default-src 'self'");
    set(&mut response, X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(&mut response, CACHE_CONTROL, "no-store, no-cache, must-revalidate, max-age=0");
    set(&mut response, PRAGMA, "no-cache");
    Ok(response)
}

async fn canary(app: &App) -> Reply {
    let Some(slug) = &app.config.canary else {
        return ok(&json!({ "status": "skipped", "reason": "no canary configured" }));
    };
    let fail = |reason: &str| {
        let body = json!({ "status": "fail", "reason": reason });
        json_reply(StatusCode::SERVICE_UNAVAILABLE, &body)
    };
    let url = format!("https://clips.twitch.tv/{slug}");
    match twitch::lookup(&app.client, &app.config.gql_url, &url, LOOKUPS_OF_THE_CANARY).await {
        Ok(clip) if clip.download_url.is_empty() => fail("no download_url"),
        Ok(clip) => ok(&json!({
            "status": "ok",
            "broadcaster": clip.broadcaster,
            "quality": clip.quality,
        })),
        Err(error) => {
            LOG.error(format!("[TwitchCanary] {slug}: {error}"));
            fail("twitch_gql_error")
        }
    }
}

async fn queue_debug(app: &Arc<App>, query: &Query) -> Reply {
    if !app.initialized() {
        app.initialize().await;
    }
    let (counts, recent) = match app.db.queue_overview().await {
        Ok(overview) => overview,
        Err(error) => {
            LOG.error(format!("Error in debug endpoint: {error}"));
            let body = json!({ "error": error, "trace": error });
            return json_reply(StatusCode::INTERNAL_SERVER_ERROR, &body);
        }
    };
    let (running, alive) = app.workers();
    let mut status = if running { "running" } else { "not running" }.to_owned();
    if query.flag("restart", false) && !running {
        app.start_workers();
        "restarted".clone_into(&mut status);
    }
    if query.flag("reset_stuck", false) {
        let reset = app.reset_stuck().await;
        status = format!("{status}, reset {reset} stuck requests");
    }
    let time = |time: Option<DateTime>| time.map(isoformat);
    let shown = |value: &Option<String>| value.clone().unwrap_or_else(|| "None".to_owned());
    let recent: Vec<Value> = recent
        .iter()
        .map(|request| {
            json!({
                "request_id": request.request_id,
                "request_type": request.request_type,
                "status": request.status,
                "created_at": time(request.created_at),
                "started_at": time(request.started_at),
                "completed_at": time(request.completed_at),
                "clip_id": request.clip_id,
                "match_id": request.match_id,
                "force_process_again": format!(
                    "http://localhost:5000/detect?clip_id={}&force=true&match_id={}",
                    shown(&request.clip_id),
                    shown(&request.match_id)
                ),
            })
        })
        .collect();
    let counts: Vec<Value> = counts
        .into_iter()
        .map(|(status, count)| json!({ "status": status, "count": count }))
        .collect();
    ok(&json!({
        "worker_status": status,
        "num_workers": app.config.workers,
        "alive_threads": alive,
        "app_initialized": app.initialized(),
        "queue_status": counts,
        "recent_requests": recent,
    }))
}

async fn queue_status(app: &App, request_id: &str, host: &str) -> Reply {
    let Some(row) = app.db.queue_row(request_id).await else {
        return refused(StatusCode::NOT_FOUND, "Request not found");
    };
    let time = |time: Option<DateTime>| time.map(isoformat);
    let mut body = json!({
        "request_id": request_id,
        "clip_id": row.clip_id,
        "status": row.status,
        "position": row.position,
        "created_at": time(row.created_at),
        "started_at": time(row.started_at),
        "completed_at": time(row.completed_at),
        "estimated_wait_seconds": row.estimated_wait_seconds,
        "estimated_completion_time": time(row.estimated_completion_time),
    });
    if matches!(row.status.as_str(), "completed" | "failed") {
        body["result_id"] = json!(row.result_id);
        let result_id = row.result_id.filter(|id| !id.is_empty());
        let wanted = row.status == "completed" && row.request_type == "clip";
        if let Some(result_id) = result_id.filter(|_| wanted) {
            if let Some(mut result) = app.db.clip_result(&result_id).await.filter(truthy) {
                with_host(&mut result, host);
                body["result"] = result;
            }
        }
    }
    ok(&body)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Clip,
    InGame,
    Draft,
}

/// The three `/detect` routes.
async fn detect(app: &Arc<App>, call: &Call, kind: Kind) -> Reply {
    let query = &call.query;
    let given = |name| query.get(name).filter(|value| !value.is_empty());
    let debug = query.flag("debug", false);
    let force = query.flag("force", false);
    let include_image = query.flag("include_image", true);
    let mut queue = query.flag("queue", true);
    if app.config.run_locally {
        queue = false;
        LOG.info("Running locally, overriding queue parameter to process immediately");
    }
    let Some(match_id) = given("match_id") else {
        return bad_request("Missing required parameter: match_id");
    };
    let Some(match_id) = python_int(match_id) else {
        return bad_request("Invalid match_id: must be a number");
    };
    let (url, id) = match (given("url"), given("clip_id")) {
        (None, None) => {
            return bad_request(
                "Missing required parameter: either url or clip_id must be provided",
            )
        }
        (None, Some(id)) => {
            let url = format!("https://clips.twitch.tv/{id}");
            LOG.info(format!("Constructed clip URL from ID: {url}"));
            (url, id.to_owned())
        }
        (Some(url), Some(id)) => (url.to_owned(), id.to_owned()),
        (Some(url), None) => match extract_clip_id(url) {
            Ok(Some(id)) => {
                LOG.info(format!("Extracted clip ID from URL: {id}"));
                (url.to_owned(), id)
            }
            Ok(None) => {
                LOG.warning(format!("Could not extract clip ID from URL: {url}"));
                (url.to_owned(), url.to_owned())
            }
            Err(error) => {
                LOG.error(format!("Exception on {}: {error}", call.path));
                return internal_error();
            }
        },
    };
    if kind == Kind::Clip {
        match urlparse(&url) {
            Ok(address) if address.scheme.is_empty() || address.netloc.is_empty() => {
                return bad_request("Invalid URL format")
            }
            Ok(address) if !address.netloc.contains("twitch.tv") => {
                LOG.warning(format!("URL may not be a Twitch clip: {url}"));
            }
            Ok(_) => {}
            Err(error) => return bad_request(&format!("URL parsing error: {error}")),
        }
    }
    let request = ClipRequest {
        url: &url,
        id: Some(&id),
        debug,
        force,
        include_image,
        queue,
        match_id: Some(&match_id),
        only_draft: kind == Kind::Draft,
        in_game: kind == Kind::InGame,
    };
    match app.clip_request(&request, Some(&call.host_url())).await {
        Ok(result) => ok(&result),
        Err(error) => {
            let title = match kind {
                Kind::Clip => "Error processing clip",
                Kind::InGame => "Error processing in-game clip",
                Kind::Draft => "Error processing draft clip",
            };
            failed(title, &error, debug)
        }
    }
}

async fn detect_stream(app: &Arc<App>, call: &Call) -> Reply {
    let query = &call.query;
    let username = query.get("username").filter(|name| !name.is_empty());
    let Some(frames) = python_int(query.get("frames").unwrap_or("3")) else {
        LOG.error(format!("Exception on {}: invalid number of frames", call.path));
        return internal_error();
    };
    let debug = query.flag("debug", false);
    let include_image = query.flag("include_image", false);
    let mut queue = query.flag("queue", true);
    if app.config.run_locally {
        queue = false;
        LOG.info("Running locally, overriding queue parameter to process immediately");
    }
    let Some(username) = username else {
        return bad_request("Missing required parameter: username");
    };
    let Some(frames) = frames.parse().ok().filter(|frames| (1..=10).contains(frames)) else {
        return bad_request("Invalid frames parameter: must be between 1 and 10");
    };
    let request = StreamRequest { username, frames, debug, include_image, queue };
    match app.stream_request(&request, Some(&call.host_url())).await {
        Ok(result) => ok(&result),
        Err(error) => failed("Error processing stream", &error, debug),
    }
}

/// What `/match` was asked for.
struct Wanted<'a> {
    match_id: &'a str,
    url: Option<&'a str>,
    host: &'a str,
    debug: bool,
    include_image: bool,
}

impl Wanted<'_> {
    /// Queues the clip for the match. `None` if its address names no clip.
    async fn submit(
        &self,
        app: &Arc<App>,
        url: &str,
        force: bool,
    ) -> Result<Option<Value>, String> {
        let Some(id) = extract_clip_id(url)? else { return Ok(None) };
        let request = ClipRequest {
            url,
            id: Some(&id),
            debug: self.debug,
            force,
            include_image: self.include_image,
            queue: true,
            match_id: Some(self.match_id),
            only_draft: false,
            in_game: false,
        };
        app.clip_request(&request, Some(self.host)).await.map(Some)
    }

    async fn submitted(&self, app: &Arc<App>, url: &str, force: bool) -> Result<Reply, String> {
        Ok(match self.submit(app, url, force).await? {
            Some(result) => ok(&result),
            None => bad_request("Could not extract clip ID from URL"),
        })
    }

    /// The player names of the draft, while the heroes are not known.
    async fn draft(&self, app: &App, status: Option<&str>, heroes_status: &str) -> Option<Reply> {
        let mut draft = app.db.latest_draft(self.match_id).await.filter(truthy)?;
        draft["match_id"] = self.match_id.into();
        if let Some(status) = status {
            draft["status"] = status.into();
        }
        draft["heroes_status"] = heroes_status.into();
        Some(ok(&draft))
    }

    async fn find(&self, app: &Arc<App>, force: bool) -> Result<Reply, String> {
        let match_id = self.match_id;
        if let Some(url) = self.url.filter(|_| force) {
            match self.submit(app, url, true).await? {
                None => return Ok(bad_request("Could not extract clip ID from URL")),
                Some(result) if result.get("queued").is_some_and(truthy) => return Ok(ok(&result)),
                Some(_) => {}
            }
        }
        let Some(found) = app.db.match_status(match_id).await else {
            return match self.url {
                Some(url) => self.submitted(app, url, false).await,
                None => Ok(json_reply(
                    StatusCode::NOT_FOUND,
                    &json!({
                        "error": "No results found for this match ID",
                        "message": "Please provide a clip_url to process",
                    }),
                )),
            };
        };
        let status = found.status.as_str();
        Ok(match status {
            "completed" => match app.db.match_result(match_id).await.filter(truthy) {
                Some(mut result) => {
                    with_host(&mut result, self.host);
                    result["match_id"] = match_id.into();
                    ok(&result)
                }
                None => json_reply(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({
                        "error": "Inconsistent state",
                        "message": "Match is marked as completed but no result found",
                    }),
                ),
            },
            "pending" | "processing" => match self.draft(app, Some(status), "waiting").await {
                Some(reply) => reply,
                None => ok(&json!({
                    "status": status,
                    "clip_id": found.clip_id,
                    "request_id": found.request_id,
                    "match_id": match_id,
                    "message": format!("Match is currently {status}"),
                })),
            },
            "draft" => match self.draft(app, None, "waiting").await {
                Some(reply) => reply,
                None => json_reply(
                    StatusCode::NOT_FOUND,
                    &json!({
                        "error": "Draft result not found",
                        "status": "draft",
                        "match_id": match_id,
                    }),
                ),
            },
            _ => match self.url {
                Some(url) => self.submitted(app, url, true).await?,
                None => match self.draft(app, Some("failed"), "failed").await {
                    Some(reply) => reply,
                    None => json_reply(
                        StatusCode::BAD_REQUEST,
                        &json!({
                            "error": "Previous processing failed",
                            "status": "failed",
                            "clip_id": found.clip_id,
                            "request_id": found.request_id,
                            "match_id": match_id,
                            "message": "Previous processing failed. Provide a clip_url to try \
                                        again.",
                        }),
                    ),
                },
            },
        })
    }
}

async fn match_route(app: &Arc<App>, call: &Call, match_id: &str) -> Reply {
    let query = &call.query;
    let Some(match_id) = python_int(match_id) else {
        return bad_request("Invalid match_id: must be a number");
    };
    let host = call.host_url();
    let debug = query.flag("debug", false);
    let wanted = Wanted {
        match_id: &match_id,
        url: query.get("clip_url").filter(|url| !url.is_empty()),
        host: &host,
        debug,
        include_image: query.flag("include_image", true),
    };
    match wanted.find(app, query.flag("force", false)).await {
        Ok(reply) => reply,
        Err(error) => failed("Error processing match", &error, debug),
    }
}

/// The CPU time of the process so far, in seconds.
fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    // The fields after the name in parentheses start with the third one.
    let fields = stat.rsplit_once(')').map_or("", |(_, fields)| fields);
    let ticks: f64 = fields
        .split_whitespace()
        .skip(11)
        .take(2)
        .filter_map(|field| field.parse::<f64>().ok())
        .sum();
    ticks / TICKS_PER_SECOND
}

async fn metrics(app: &App) -> Reply {
    let (started, before) = (Instant::now(), cpu_seconds());
    tokio::time::sleep(Duration::from_secs(1)).await;
    let percent = (cpu_seconds() - before) / started.elapsed().as_secs_f64() * 100.0;
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name));
        line.and_then(|line| line.split_whitespace().next()?.parse::<u32>().ok()).unwrap_or(0)
    };
    ok(&json!({
        "cpu_percent": (percent * 10.0).round() / 10.0,
        "memory_mb": f64::from(field("VmRSS:")) / 1024.0,
        "num_threads": field("Threads:"),
        "worker_running": app.workers().0,
        "app_initialized": app.initialized(),
    }))
}

async fn answer(app: Arc<App>, call: Call) -> Reply {
    if !app.initialized() {
        LOG.info("Initializing app before first request...");
        app.initialize().await;
    }
    let readable = matches!(call.method, Method::GET | Method::HEAD | Method::OPTIONS);
    let Some(found) = route(&call.path) else {
        let merged = merge_slashes(&call.path);
        return match route(&merged) {
            Some(_) if readable => redirect(&call, &merged),
            Some(_) => not_allowed(),
            None => not_found(),
        };
    };
    if call.method == Method::OPTIONS {
        let mut response = reply(StatusCode::OK, HTML, Body::empty());
        set(&mut response, ALLOW, METHODS);
        return response;
    }
    if !readable {
        return not_allowed();
    }
    let public = matches!(found, Route::Health | Route::Canary);
    let key = app.config.api_key.as_ref().map(String::as_bytes);
    if !public && !app.config.run_locally && (call.key.is_none() || call.key.as_deref() != key) {
        LOG.warning(format!("Unauthorized access attempt: {} - {}", call.remote, call.path));
        return refused(StatusCode::UNAUTHORIZED, "Unauthorized. Valid API key required.");
    }
    match found {
        Route::Health => ok(&json!({ "status": "ok", "service": "dota-hero-detection-api" })),
        Route::Canary => canary(&app).await,
        Route::QueueDebug => queue_debug(&app, &call.query).await,
        Route::QueueStatus(id) => queue_status(&app, id, &call.host_url()).await,
        Route::Image(name) => image(&app, name, &call.headers),
        Route::Detect => detect(&app, &call, Kind::Clip).await,
        Route::DetectInGame => detect(&app, &call, Kind::InGame).await,
        Route::DetectDraft => detect(&app, &call, Kind::Draft).await,
        Route::DetectStream => detect_stream(&app, &call).await,
        Route::Metrics => metrics(&app).await,
        Route::Match(match_id) => match_route(&app, &call, match_id).await,
    }
}

async fn handle(
    State(app): State<Arc<App>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    request: Request,
) -> Reply {
    let headers = request.headers();
    let text = |name| headers.get(name).and_then(|value: &HeaderValue| value.to_str().ok());
    let path = percent_decode_str(request.uri().path()).decode_utf8_lossy().into_owned();
    let path = match path.strip_prefix('/') {
        Some(rest) => format!("/{}", rest.trim_start_matches('/')),
        None => path,
    };
    let raw_query = request.uri().query().unwrap_or_default().to_owned();
    let call = Call {
        method: request.method().clone(),
        path,
        query: Query::parse(&raw_query),
        raw_query,
        headers: headers.clone(),
        host: text(HOST.as_str())
            .map_or_else(|| format!("localhost:{}", app.config.port), str::to_owned),
        key: headers.get("x-api-key").map(|key| key.as_bytes().to_vec()).filter(|k| !k.is_empty()),
        remote: remote.ip().to_string(),
    };
    // The work goes on when the caller gives up, as it does under gunicorn.
    let path = call.path.clone();
    tokio::spawn(answer(app, call)).await.unwrap_or_else(|error| {
        LOG.error(format!("Exception on {path}: {error}"));
        internal_error()
    })
}

pub fn router(app: Arc<App>) -> Router {
    Router::new().fallback(handle).with_state(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_paths_as_werkzeug_does() {
        for path in ["/health", "/match/5", "/match/5;x", "/queue/status/a", "/images/.."] {
            assert!(route(path).is_some(), "{path}");
        }
        for path in ["/", "/health/", "/match", "/match/", "/match/a/b", "/HEALTH", "*"] {
            assert!(route(path).is_none(), "{path}");
        }
        assert_eq!(merge_slashes("/queue//status///x"), "/queue/status/x");
    }
}
