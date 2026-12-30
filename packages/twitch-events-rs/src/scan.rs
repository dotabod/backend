//! Reads all subscriptions from Twitch once. Port of `fetch-existing-subscriptions.ts`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::{log, twitch};
use futures_util::future::{BoxFuture, Shared};
use futures_util::FutureExt;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;

use crate::event::Event;
use crate::{lock, minutes, percent, Events};

const ATTEMPTS: u32 = 6;
const RETRY_AFTER: Duration = Duration::from_secs(1);
const RETRY_AT_MOST: Duration = Duration::from_secs(120);
const LOG_EVERY: Duration = Duration::from_secs(5);

/// A scan that all callers wait for together.
pub(crate) type Running = Shared<BoxFuture<'static, Result<(), Error>>>;

#[derive(Clone, Debug)]
pub(crate) enum Error {
    /// The reset is when the rate limit ends, in Unix seconds.
    Status {
        status: u16,
        reset: Option<i64>,
    },
    Twitch(twitch::Error),
    Unreadable,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status { status, .. } => {
                write!(formatter, "Subscription page request failed with status {status}")
            }
            Self::Twitch(error) => error.fmt(formatter),
            Self::Unreadable => formatter.write_str("Subscription page is not readable"),
        }
    }
}

// A status or type that Twitch adds later must not fail the whole page, because then no scan
// could ever complete.
#[derive(Deserialize)]
struct Page<'a> {
    #[serde(borrow)]
    data: Vec<Found<'a>>,
    pagination: Option<Pagination>,
    total: Option<usize>,
}

#[derive(Deserialize)]
struct Pagination {
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct Found<'a> {
    #[serde(borrow)]
    condition: Condition<'a>,
    #[serde(borrow)]
    id: Cow<'a, str>,
    #[serde(borrow)]
    status: Cow<'a, str>,
    #[serde(borrow)]
    transport: Transport<'a>,
    #[serde(borrow, rename = "type")]
    event: Cow<'a, str>,
}

#[derive(Deserialize)]
struct Condition<'a> {
    #[serde(borrow)]
    broadcaster_user_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    user_id: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct Transport<'a> {
    #[serde(borrow)]
    method: Cow<'a, str>,
}

/// Only for the logs.
struct Progress {
    started: Instant,
    logged: Instant,
    pages: usize,
    stored: usize,
    total: usize,
    statuses: BTreeMap<String, usize>,
}

impl Events {
    /// Scans until one scan completes. Callers that overlap share the scan in progress.
    pub(crate) async fn load_subscriptions(self: &Arc<Self>) -> Result<(), Error> {
        {
            let known = self.known();
            // An empty list is more likely a bad answer than an account without subscriptions.
            if known.scanned && !known.subscriptions.is_empty() {
                return Ok(());
            }
        }
        let running = lock(&self.scan)
            .get_or_insert_with(|| {
                let events = Arc::clone(self);
                let scan = async move {
                    let result = events.scan().await;
                    *lock(&events.scan) = None;
                    result
                };
                scan.boxed().shared()
            })
            .clone();
        running.await
    }

    async fn scan(&self) -> Result<(), Error> {
        log::info("[TWITCHEVENTS] Fetching existing subscriptions", json!({}));
        self.known().unused.clear();
        let now = Instant::now();
        let mut progress = Progress {
            started: now,
            logged: now,
            pages: 0,
            stored: 0,
            total: 0,
            statuses: BTreeMap::new(),
        };
        let mut cursor = None;
        loop {
            match self.read_page_patiently(cursor.as_deref(), &mut progress).await {
                Ok(next) => cursor = next,
                Err(error) => {
                    self.known().failed_scans += 1;
                    return Err(error);
                }
            }
            progress.pages += 1;
            self.log_progress(&mut progress);
            if cursor.is_none() {
                break;
            }
        }
        {
            let mut known = self.known();
            known.scanned = true;
            known.failed_scans = 0;
            known.conflicts.clear();
        }
        self.log_summary(&progress);
        Ok(())
    }

    /// Waits outside the limiter, so other requests can run in the meantime.
    async fn read_page_patiently(
        &self,
        cursor: Option<&str>,
        progress: &mut Progress,
    ) -> Result<Option<String>, Error> {
        let mut attempt = 1;
        let mut renew_token = false;
        loop {
            let error = match self.read_page(cursor, renew_token, progress).await {
                Err(error) if attempt < ATTEMPTS => error,
                result => return result,
            };
            let delay = retry_delay(attempt, &error, Timestamp::now().as_second());
            log::warn(
                "[TWITCHEVENTS] Subscription page failed, retrying",
                json!({
                    "attempt": attempt,
                    "delayMs": delay.as_millis() as u64,
                    "error": error.to_string()
                }),
            );
            self.wait(delay).await;
            renew_token = matches!(error, Error::Status { status: 401, .. });
            attempt += 1;
        }
    }

    /// Stores one page and returns where the next one starts.
    async fn read_page(
        &self,
        cursor: Option<&str>,
        renew_token: bool,
        progress: &mut Progress,
    ) -> Result<Option<String>, Error> {
        let request = async {
            if renew_token {
                self.twitch.renew_app_token().await.map_err(Error::Twitch)?;
            }
            let answer = self.twitch.subscriptions(cursor).await.map_err(Error::Twitch)?;
            self.limiter.update(answer.limits);
            match answer.status {
                200 => Ok(answer.body),
                429 => Err(Error::Status { status: 429, reset: answer.limits.reset }),
                status => Err(Error::Status { status, reset: None }),
            }
        };
        let body = self.limiter.run(request).await?;
        let page: Page<'_> = serde_json::from_slice(&body).map_err(|_| Error::Unreadable)?;
        if progress.total == 0 {
            progress.total = page.total.unwrap_or_default();
        }
        for found in &page.data {
            self.store(found, progress);
        }
        let cursor = page.pagination.and_then(|pagination| pagination.cursor);
        Ok(cursor.filter(|cursor| !cursor.is_empty()))
    }

    fn store(&self, found: &Found<'_>, progress: &mut Progress) {
        let Some(event) = Event::named(&found.event) else { return };
        let mut known = self.known();
        let Condition { broadcaster_user_id, user_id } = &found.condition;
        let channel_id = broadcaster_user_id.as_deref().or(user_id.as_deref()).unwrap_or_default();
        if channel_id.is_empty() || found.transport.method == "webhook" {
            known.unused.push(found.id.clone().into_owned());
            return;
        }
        if let Some(count) = progress.statuses.get_mut(&*found.status) {
            *count += 1;
        } else {
            progress.statuses.insert(found.status.clone().into_owned(), 1);
        }
        // It can never deliver again. Leaving it out gets it created on the current conduit.
        if found.status != "conduit_deleted" {
            known.subscriptions.insert(channel_id, event, &found.id);
            progress.stored += 1;
        }
    }

    fn log_progress(&self, progress: &mut Progress) {
        if !progress.stored.is_multiple_of(1000) && progress.logged.elapsed() <= LOG_EVERY {
            return;
        }
        progress.logged = Instant::now();
        let known = self.known();
        log::info(
            "[TWITCHEVENTS] Subscription fetch progress",
            json!({
                "broadcasters": known.subscriptions.len(),
                "cleanup": known.unused.len(),
                "pages": progress.pages,
                "percent": percent(progress.stored, progress.total),
                "processed": progress.stored,
                "rateLimit": self.limiter.status(),
                "timeElapsed": minutes(progress.started.elapsed()),
                "total": progress.total
            }),
        );
    }

    fn log_summary(&self, progress: &Progress) {
        let time = progress.started.elapsed();
        let rate = progress.stored as f64 / time.as_secs_f64().max(0.001);
        let known = self.known();
        log::info(
            "[TWITCHEVENTS] Finished loading subscriptions",
            json!({
                "rateLimit": self.limiter.status(),
                "statusBreakdown": progress.statuses,
                "timing": {
                    "averageRate": format!("{} subs/sec", rate.round()),
                    "pagesProcessed": progress.pages,
                    "totalTime": minutes(time)
                },
                "total": {
                    "broadcasters": known.subscriptions.len(),
                    "cleanupNeeded": known.unused.len(),
                    "subscriptions": progress.stored
                }
            }),
        );
    }
}

/// `now` is in Unix seconds.
fn retry_delay(attempt: u32, error: &Error, now: i64) -> Duration {
    let backoff = RETRY_AFTER * 2_u32.pow(attempt - 1);
    let reset = match error {
        Error::Status { reset: Some(reset), .. } => (reset - now).max(0).unsigned_abs(),
        _ => 0,
    };
    backoff.max(Duration::from_secs(reset)).min(RETRY_AT_MOST)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_longer_each_time_and_at_least_until_the_reset() {
        let delays = [1, 2, 3, 4, 5].map(|it| retry_delay(it, &Error::Unreadable, 0).as_secs());
        assert_eq!(delays, [1, 2, 4, 8, 16]);
        let limited = |reset| Error::Status { status: 429, reset: Some(reset) };
        for (reset, seconds) in [(1040, 40), (900, 1), (9000, 120)] {
            assert_eq!(retry_delay(1, &limited(reset), 1000).as_secs(), seconds);
        }
    }
}
