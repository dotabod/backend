//! Tells the Uptime Kuma push monitors whether something works. Port of `heartbeat.ts`.

use std::future::Future;
use std::time::Duration;

use serde_json::json;
use tokio::time::{interval, Instant};

use crate::log;

const EVERY: Duration = Duration::from_secs(30);
const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Status {
    pub up: bool,
    pub message: String,
}

/// Starts pinging `url`, or does nothing without one. Reports down only after the check has
/// failed for as long as `patience`.
pub fn start<F, S>(name: &'static str, url: Option<String>, patience: Duration, check: F)
where
    F: Fn() -> S + Send + 'static,
    S: Future<Output = Status> + Send,
{
    let Some(url) = url.filter(|url| !url.is_empty()) else {
        log::warn(&format!("{name}: push URL not set, heartbeat disabled"), json!({}));
        return;
    };
    tokio::spawn(async move {
        let client = reqwest::Client::new();
        let mut ticks = interval(EVERY);
        let mut down_since = None;
        loop {
            ticks.tick().await;
            let Status { up, message } = check().await;
            let down_for = if up {
                down_since = None;
                None
            } else {
                Some(down_since.get_or_insert_with(Instant::now).elapsed())
            };
            let status = if down_for.is_none_or(|time| time < patience) { "up" } else { "down" };
            let query = [("status", status), ("msg", message.as_str())];
            let sent = client.get(&url).query(&query).timeout(TIMEOUT).send().await;
            if let Err(error) = sent {
                // The address is a secret of the monitor.
                let error = error.without_url().to_string();
                log::error(&format!("{name}: failed to send heartbeat"), json!({ "error": error }));
            }
        }
    });
}
