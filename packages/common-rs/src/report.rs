//! Sends errors to Sentry when `SENTRY_DSN` is set. Port of `error-reporter.ts`.
//!
//! `log::error` reports by itself. Only fields known to be safe leave the host, and all text is
//! scrubbed, because user IDs double as overlay and GSI tokens.

use std::collections::HashMap;
use std::sync::{mpsc as blocking, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use std::{env, io, panic, process, thread};

use aws_lc_rs::rand;
use jiff::Timestamp;
use regex_lite::Regex;
use reqwest::header::RETRY_AFTER;
use reqwest::{Client, StatusCode, Url};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::{log, scrub, time, Object};

const EXIT_AFTER: Duration = Duration::from_secs(2);
const REPEAT_AFTER: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const PAUSE_AFTER_REFUSAL: Duration = Duration::from_secs(60);
const MAX_OPERATIONS: usize = 500;
const MAX_WAITING: usize = 64;

const SAFE_FIELDS: [&str; 19] = [
    "attempt",
    "code",
    "command",
    "commandKey",
    "count",
    "dropReasonCode",
    "eventName",
    "handlerName",
    "heroId",
    "heroName",
    "matchId",
    "match_id",
    "reason",
    "settingKey",
    "stage",
    "state",
    "status",
    "type",
    // Not a field in Node, where the client adds the location to the stack.
    "location",
];

static REPORTER: OnceLock<Option<Reporter>> = OnceLock::new();

/// Call this first in `main`. From then on a panic anywhere, also in a task, is reported and ends
/// the process with code 1, as an uncaught error does in Node.
pub fn start() {
    panic::set_hook(Box::new(|panic| {
        let error = panic.payload_as_str().unwrap_or("unknown panic");
        let location = panic.location().map(ToString::to_string);
        log::error(
            "Unhandled error occurred. Exiting...",
            json!({ "error": error, "location": location }),
        );
        exit_after_reporting(1);
    }));
}

/// Exits once the errors logged so far have been sent, or after two seconds.
pub fn exit_after_reporting(code: i32) -> ! {
    if let Some(Some(reporter)) = REPORTER.get() {
        reporter.flush(EXIT_AFTER);
    }
    process::exit(code)
}

pub(crate) fn error(message: &str, fields: &Value) {
    if let Some(reporter) = reporter() {
        reporter.report(message, fields);
    }
}

/// An error of a service whose Node or Python version groups by the logger that wrote it, and
/// by the message without its numbers, so that worker names and attempt counts do not split one
/// problem into many issues.
pub fn grouped(service: &str, logger: &str, message: &str) {
    if let Some(reporter) = reporter() {
        reporter.report_grouped(service, logger, message);
    }
}

fn reporter() -> Option<&'static Reporter> {
    let from_env = || {
        let read = |name| env::var(name).ok().filter(|value| !value.is_empty());
        // The image sets this to the package path, such as packages/dota.
        let service = read("SERVICE_CONTEXT");
        let service = service.as_deref().and_then(|path| path.rsplit('/').next());
        let source = Source {
            environment: read("DOTABOD_ENV").unwrap_or_else(|| "production".to_owned()),
            // Coolify sets the second where it builds the image itself.
            release: read("COMMIT_HASH").or_else(|| read("SOURCE_COMMIT")),
            service: service.unwrap_or("unknown").to_owned(),
        };
        Reporter::new(&read("SENTRY_DSN")?, source)
            .inspect_err(|error| eprintln!("Could not start reporting errors: {error}"))
            .ok()
    };
    REPORTER.get_or_init(from_env).as_ref()
}

struct Source {
    environment: String,
    release: Option<String>,
    service: String,
}

struct Repeated {
    skipped: u32,
    until: Instant,
}

enum Job {
    Send(String),
    Flush(blocking::Sender<()>),
}

struct Reporter {
    jobs: mpsc::Sender<Job>,
    recent: Mutex<HashMap<String, Repeated>>,
    source: Source,
}

impl Reporter {
    fn new(dsn: &str, source: Source) -> io::Result<Self> {
        let address = envelope_address(dsn).ok_or(io::ErrorKind::InvalidInput)?;
        let (jobs, waiting) = mpsc::channel(MAX_WAITING);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        // Its own thread, so that errors still get out while the process is ending.
        thread::Builder::new()
            .name("errors".to_owned())
            .spawn(move || runtime.block_on(deliver(address, waiting)))?;
        Ok(Self { jobs, recent: Mutex::default(), source })
    }

    fn report(&self, message: &str, fields: &Value) {
        let operation = scrub::text(message);
        let Some(skipped) = self.count_skipped(&operation) else { return };
        let mut extra = safe_fields(fields);
        extra.insert("error".to_owned(), failure(fields).into());
        extra.insert("skipped".to_owned(), skipped.into());
        let service = &self.source.service;
        self.send(json!({
            "extra": extra,
            "fingerprint": [service, operation],
            "message": operation,
            "server_name": service,
            "tags": { "operation": shortened(&operation), "service": service }
        }));
    }

    fn report_grouped(&self, service: &str, logger: &str, message: &str) {
        static NUMBERS: LazyLock<Regex> =
            LazyLock::new(|| Regex::new("[0-9]+").expect("the pattern is valid"));
        let operation = scrub::text(message);
        let group = NUMBERS.replace_all(&operation, "N");
        let Some(skipped) = self.count_skipped(&group) else { return };
        self.send(json!({
            "extra": { "message": operation, "skipped": skipped },
            "fingerprint": [service, logger, group],
            "message": operation,
            "server_name": service,
            "tags": { "operation": shortened(&group), "service": service }
        }));
    }

    /// An outage can log the same failure thousands of times. One report a minute is enough, with
    /// the number left out attached to the next one.
    fn count_skipped(&self, operation: &str) -> Option<u32> {
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if let Some(previous) = recent.get_mut(operation).filter(|previous| now < previous.until) {
            previous.skipped += 1;
            return None;
        }
        if recent.len() >= MAX_OPERATIONS {
            recent.clear();
        }
        let next = Repeated { skipped: 0, until: now + REPEAT_AFTER };
        Some(recent.insert(operation.to_owned(), next).map_or(0, |previous| previous.skipped))
    }

    /// Sends an event as three lines of JSON: the header, the header of the only item, and
    /// that item.
    fn send(&self, mut event: Value) {
        let mut id = [0; 16];
        // Without an ID, Sentry picks one.
        let _ = rand::fill(&mut id);
        let id = format!("{:032x}", u128::from_be_bytes(id));
        let now = Timestamp::now();
        event["contexts"] = json!({ "runtime": { "name": "rust" } });
        event["environment"] = self.source.environment.as_str().into();
        event["event_id"] = id.as_str().into();
        event["level"] = "error".into();
        event["platform"] = "native".into();
        event["release"] = self.source.release.as_deref().into();
        event["timestamp"] = (now.as_millisecond() as f64 / 1000.0).into();
        let header = json!({ "event_id": id, "sent_at": time::iso(now) });
        let envelope = format!("{header}\n{{\"type\":\"event\"}}\n{event}");
        // Full only if Sentry is down, and then the container logs have to do.
        let _ = self.jobs.try_send(Job::Send(envelope));
    }

    fn flush(&self, within: Duration) {
        let (done, wait) = blocking::channel();
        if self.jobs.try_send(Job::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(within);
        }
    }
}

/// Sentry limits the length of a tag.
fn shortened(operation: &str) -> String {
    operation.chars().take(200).collect()
}

async fn deliver(address: Url, mut jobs: mpsc::Receiver<Job>) {
    let client = Client::new();
    let mut paused_until = Instant::now();
    while let Some(job) = jobs.recv().await {
        let envelope = match job {
            Job::Send(envelope) if Instant::now() >= paused_until => envelope,
            Job::Send(_) => continue,
            Job::Flush(done) => {
                let _ = done.send(());
                continue;
            }
        };
        let request = client.post(address.clone()).timeout(REQUEST_TIMEOUT).body(envelope);
        match request.send().await {
            Ok(response) if response.status() == StatusCode::TOO_MANY_REQUESTS => {
                let seconds = response.headers().get(RETRY_AFTER);
                let seconds = seconds.and_then(|value| value.to_str().ok()?.parse().ok());
                paused_until =
                    Instant::now() + seconds.map_or(PAUSE_AFTER_REFUSAL, Duration::from_secs);
            }
            Ok(_) => {}
            Err(error) => eprintln!("Could not report an error to Sentry: {}", error.without_url()),
        }
    }
}

/// Turns `https://key@host/12` into the address that takes envelopes for project 12.
fn envelope_address(dsn: &str) -> Option<Url> {
    let mut address = Url::parse(dsn).ok()?;
    let key = address.username().to_owned();
    let (parent, project) = address.path().rsplit_once('/')?;
    let path = format!("{parent}/api/{project}/envelope/");
    address.set_path(&path);
    address.set_query(Some(&format!("sentry_version=7&sentry_key={key}")));
    address.set_username("").ok()?;
    address.set_password(None).ok()?;
    Some(address)
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(_) | Value::Bool(_) => Some(value.to_string()),
        _ => None,
    }
}

fn safe_fields(fields: &Value) -> Object {
    let read = |key: &&str| {
        let value = scalar(fields.get(*key)?)?;
        // A match ID is public and is the first thing anyone looks up.
        let value = match *key {
            "matchId" | "match_id" => value.chars().take(20).collect(),
            _ => scrub::text(&value),
        };
        Some(((*key).to_owned(), value.into()))
    };
    SAFE_FIELDS.iter().filter_map(read).collect()
}

/// The error that was logged, as text or as an object from the database or Twitch. Other parts
/// of such an object can quote row contents.
fn failure(fields: &Value) -> Option<String> {
    ["error", "e", "err"].iter().filter_map(|key| fields.get(*key)).find_map(|error| {
        let text = match error {
            Value::String(text) => text.clone(),
            _ => {
                let code = scalar(&error["code"]);
                format!("{}: {}", code.as_deref().unwrap_or("no code"), error["message"].as_str()?)
            }
        };
        Some(scrub::text(&text))
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::Uri;
    use axum::Router;

    use super::*;

    type Received = Arc<Mutex<Vec<(String, String)>>>;

    async fn sentry(status: StatusCode) -> (Reporter, Received) {
        let received = Received::default();
        let app = Router::new()
            .fallback(move |State(received): State<Received>, uri: Uri, body: Bytes| async move {
                let body = String::from_utf8(body.to_vec()).unwrap();
                received.lock().unwrap().push((uri.to_string(), body));
                status
            })
            .with_state(Arc::clone(&received));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dsn = format!("http://public@{}/1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let source = Source {
            environment: "test".to_owned(),
            release: Some("abc123".to_owned()),
            service: "dota".to_owned(),
        };
        (Reporter::new(&dsn, source).unwrap(), received)
    }

    async fn sent(reporter: Reporter, received: &Received) -> Vec<Value> {
        let flush = move || reporter.flush(Duration::from_secs(5));
        tokio::task::spawn_blocking(flush).await.unwrap();
        let received = received.lock().unwrap();
        let event = |(_, body): &(String, String)| {
            serde_json::from_str(body.lines().last().unwrap()).unwrap()
        };
        received.iter().map(event).collect()
    }

    #[tokio::test]
    async fn sends_the_message_with_its_source_and_safe_fields_only() {
        let (reporter, received) = sentry(StatusCode::OK).await;
        let user = "cm3x9k2p10000abcd1234efgh";
        reporter.report(
            &format!("Failed for {user}"),
            &json!({
                "error": { "code": "23505", "details": user, "message": format!("duplicate {user}") },
                "matchId": "8123456789",
                "status": 502,
                "token": user,
                "type": "Bearer abc.def"
            }),
        );
        let events = sent(reporter, &received).await;
        let received = received.lock().unwrap();
        let (address, body) = &received[0];
        assert_eq!(address, "/api/1/envelope/?sentry_version=7&sentry_key=public");
        assert_eq!(body.lines().count(), 3);
        for secret in [user, "abc.def"] {
            assert!(!body.contains(secret));
        }
        let event = &events[0];
        assert_eq!(event["message"], "Failed for <id>");
        assert_eq!(event["fingerprint"], json!(["dota", "Failed for <id>"]));
        assert_eq!(event["tags"], json!({ "operation": "Failed for <id>", "service": "dota" }));
        assert_eq!(
            (&event["release"], &event["environment"], &event["server_name"]),
            (&json!("abc123"), &json!("test"), &json!("dota"))
        );
        assert_eq!(
            event["extra"],
            json!({
                "matchId": "8123456789",
                "status": "502",
                "type": "Bearer <redacted>",
                "error": "23505: duplicate <id>",
                "skipped": 0
            })
        );
    }

    #[tokio::test]
    async fn reports_a_repeating_failure_once_and_counts_the_rest() {
        let (reporter, received) = sentry(StatusCode::OK).await;
        for _ in 0..50 {
            reporter.report("Supabase is down", &Value::Null);
        }
        reporter.report("Something else", &Value::Null);
        let expired = Instant::now();
        reporter.recent.lock().unwrap().get_mut("Supabase is down").unwrap().until = expired;
        reporter.report("Supabase is down", &Value::Null);
        let events = sent(reporter, &received).await;
        let counts: Vec<_> =
            events.iter().map(|event| (&event["message"], &event["extra"]["skipped"])).collect();
        assert_eq!(
            counts,
            [
                (&json!("Supabase is down"), &json!(0)),
                (&json!("Something else"), &json!(0)),
                (&json!("Supabase is down"), &json!(49))
            ]
        );
    }

    #[tokio::test]
    async fn groups_by_logger_and_message_without_numbers() {
        let (reporter, received) = sentry(StatusCode::OK).await;
        reporter.report_grouped("clip-processor", "api_server", "Worker-1 failed after 2 tries");
        reporter.report_grouped("clip-processor", "api_server", "Worker-3 failed after 9 tries");
        let events = sent(reporter, &received).await;
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event["message"], "Worker-1 failed after 2 tries");
        assert_eq!(
            event["fingerprint"],
            json!(["clip-processor", "api_server", "Worker-N failed after N tries"])
        );
        assert_eq!(
            event["tags"],
            json!({ "operation": "Worker-N failed after N tries", "service": "clip-processor" })
        );
        assert_eq!(event["server_name"], "clip-processor");
        assert_eq!(
            event["extra"],
            json!({ "message": "Worker-1 failed after 2 tries", "skipped": 0 })
        );
    }

    #[tokio::test]
    async fn pauses_when_sentry_asks_for_it() {
        let (reporter, received) = sentry(StatusCode::TOO_MANY_REQUESTS).await;
        reporter.report("one", &Value::Null);
        reporter.report("two", &Value::Null);
        assert_eq!(sent(reporter, &received).await.len(), 1);
    }

    #[test]
    fn understands_the_address() {
        let address = envelope_address("https://key@sentry.example.com/prefix/12").unwrap();
        assert_eq!(
            address.as_str(),
            "https://sentry.example.com/prefix/api/12/envelope/?sentry_version=7&sentry_key=key"
        );
        assert!(envelope_address("nonsense").is_none());
    }
}
