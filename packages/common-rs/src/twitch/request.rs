//! Sends requests and decides which ones to repeat.

use std::error::Error as _;
use std::future::Future;
use std::time::Duration;

use bytes::Bytes;
use jiff::Timestamp;
use reqwest::header::HeaderMap;
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::sleep;

use super::{Error, Twitch};
use crate::log;

/// How often twurple repeats a request after a lost connection or a server error.
const REPEATS: u32 = 3;
const REPEAT_AFTER: Duration = Duration::from_millis(500);
/// Twitch refills a bucket every minute.
const RESET_AT_MOST: i64 = 120;

/// The state of a rate limit bucket. A part Twitch did not send is `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Limits {
    pub limit: Option<i64>,
    pub remaining: Option<i64>,
    /// When the bucket is full again, in Unix seconds.
    pub reset: Option<i64>,
}

impl Limits {
    fn read(headers: &HeaderMap) -> Self {
        let read = |name| headers.get(name)?.to_str().ok()?.parse().ok();
        Self {
            limit: read("ratelimit-limit"),
            remaining: read("ratelimit-remaining"),
            reset: read("ratelimit-reset"),
        }
    }
}

/// What Twitch answered, whatever the status, for callers that handle each status themselves.
#[derive(Clone, Debug)]
pub struct Answer {
    pub status: u16,
    pub limits: Limits,
    pub body: Bytes,
}

impl Answer {
    /// Twitch's own error message, or an empty text.
    pub fn message(&self) -> String {
        #[derive(Deserialize)]
        struct Problem {
            message: String,
        }
        serde_json::from_slice(&self.body).map_or_else(|_| String::new(), |it: Problem| it.message)
    }

    pub(super) fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub(super) fn refusal(&self) -> Error {
        Error::Refused { status: self.status, message: self.message() }
    }

    /// Seconds until an empty bucket is full again. Twitch also uses status 429 for limits of
    /// single endpoints, which waiting does not help with.
    fn retry_after(&self) -> Option<Duration> {
        if self.status != 429 || self.limits.remaining.is_some_and(|remaining| remaining > 0) {
            return None;
        }
        let seconds = self.limits.reset? - Timestamp::now().as_second();
        Some(Duration::from_secs(seconds.clamp(1, RESET_AT_MOST).unsigned_abs()))
    }
}

/// Whose token a request needs.
#[derive(Clone, Copy)]
pub(super) enum As<'a> {
    App,
    User { id: &'a str, scope: Option<&'static str> },
}

pub(super) struct Request<'a> {
    pub method: Method,
    pub path: &'static str,
    pub query: &'a [(&'a str, &'a str)],
    pub body: Option<Value>,
}

impl Request<'_> {
    pub(super) fn get(path: &'static str) -> Self {
        Self::new(Method::GET, path)
    }

    pub(super) fn new(method: Method, path: &'static str) -> Self {
        Self { method, path, query: &[], body: None }
    }
}

/// Every Helix answer with content is a list.
pub(super) fn list<T: DeserializeOwned>(path: &'static str, body: &[u8]) -> Result<Vec<T>, Error> {
    #[derive(Deserialize)]
    struct List<T> {
        data: Vec<T>,
    }
    let list: Result<List<T>, _> = serde_json::from_slice(body);
    list.map(|list| list.data).map_err(|_| Error::Unreadable(path))
}

impl Twitch {
    /// Handles everything twurple's client does: a fresh token after a 401, waiting for the rate
    /// limit, and repeating after a lost connection or a server error.
    pub(super) async fn call(&self, who: As<'_>, request: Request<'_>) -> Result<Bytes, Error> {
        let token = self.token(who).await?;
        let mut answer = self.send_patiently(&request, &token).await?;
        if answer.status == 401 {
            let token = self.renew(who, &token).await?;
            answer = self.send_patiently(&request, &token).await?;
        }
        if answer.is_success() {
            Ok(answer.body)
        } else {
            Err(answer.refusal())
        }
    }

    async fn send_patiently(&self, request: &Request<'_>, token: &str) -> Result<Answer, Error> {
        let mut repeats = 0;
        loop {
            let result = self.send(request, token).await;
            match &result {
                Ok(answer) => {
                    if let Some(wait) = answer.retry_after() {
                        sleep(wait).await;
                        continue;
                    }
                    if answer.status < 500 {
                        return result.map_err(Failure::into);
                    }
                }
                Err(Failure::Unsent(_)) => {}
                // Twurple reads the answer after its last chance to repeat the request.
                Err(Failure::Unanswered(_)) => return result.map_err(Failure::into),
            }
            if repeats == REPEATS {
                return result.map_err(Failure::into);
            }
            sleep(REPEAT_AFTER * 2_u32.pow(repeats)).await;
            repeats += 1;
        }
    }

    /// Sends a request once with the app token.
    pub(super) async fn once(&self, request: Request<'_>) -> Result<Answer, Error> {
        let token = self.app_token().await?;
        Ok(self.send(&request, &token).await?)
    }

    async fn send(&self, request: &Request<'_>, token: &str) -> Result<Answer, Failure> {
        let url = format!("{}/{}", self.config.api_url, request.path);
        let mut builder = self
            .http
            .request(request.method.clone(), url)
            .query(request.query)
            .header("Client-Id", &self.config.client_id)
            .bearer_auth(token);
        if let Some(body) = &request.body {
            builder = builder.json(body);
        }
        receive(builder).await
    }
}

/// Sends a request once and reads the whole answer.
pub(super) async fn receive(request: reqwest::RequestBuilder) -> Result<Answer, Failure> {
    let response = request.send().await.map_err(|error| {
        // After a timeout Twitch may still be working on it.
        let unsure = error.is_timeout() && !error.is_connect();
        let reason = explain(error);
        if unsure {
            Failure::Unanswered(reason)
        } else {
            Failure::Unsent(reason)
        }
    })?;
    let status = response.status().as_u16();
    let limits = Limits::read(response.headers());
    let body = response.bytes().await.map_err(|error| Failure::Unanswered(explain(error)))?;
    Ok(Answer { status, limits, body })
}

pub(super) enum Failure {
    /// The connection failed before an answer began.
    Unsent(String),
    /// The answer did not arrive completely or in time.
    Unanswered(String),
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        let (Failure::Unsent(reason) | Failure::Unanswered(reason)) = failure;
        Self::Network(reason)
    }
}

/// The address can hold IDs and secrets, so only the causes are kept.
fn explain(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        text = format!("{text}: {error}");
        cause = error.source();
    }
    text
}

/// Repeats a call that lost its connection. Port of `retry-transient.ts`.
pub(super) async fn retry<T, F>(label: &str, call: impl Fn() -> F) -> Result<T, Error>
where
    F: Future<Output = Result<T, Error>>,
{
    const RETRIES: u32 = 2;
    let mut attempt = 0;
    loop {
        let result = call().await;
        if attempt == RETRIES || !matches!(result, Err(Error::Network(_))) {
            return result;
        }
        let delay = Duration::from_millis(250) * 2_u32.pow(attempt);
        attempt += 1;
        log::info(
            "[TWITCH] Retrying after transient network error",
            json!({
                "attempt": attempt,
                "delayMs": delay.as_millis() as u64,
                "label": label,
                "retries": RETRIES
            }),
        );
        sleep(delay).await;
    }
}
