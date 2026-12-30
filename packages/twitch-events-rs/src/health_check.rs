//! Finds and creates missing critical subscriptions. Port of `subscription-health-check.ts`.
//!
//! The others are only created when a streamer signs up or returns, because checking them here
//! never found anything.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use futures_util::future::join_all;
use serde_json::json;
use tokio::time::Instant;

use crate::event::Event;
use crate::subscribe::{Error, Outcome};
use crate::{minutes, percent, Events};

const CRITICAL: [Event; 4] = [Event::ONLINE, Event::OFFLINE, Event::USER_UPDATE, Event::CHAT];
/// How many channels are repaired at the same time.
const CHUNK: usize = 25;
const EXAMPLES: usize = 10;
const FAILED_SCANS_BEFORE_PARTIAL_REPAIR: u32 = 3;
/// Leaves room for the next check to try the scan again.
const PARTIAL_REPAIR_AT_MOST: Duration = Duration::from_secs(4 * 60);
const LOG_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub users: usize,
    pub users_with_issues: usize,
    pub fixed: usize,
    /// How often each error happened.
    pub errors: BTreeMap<String, usize>,
}

impl Events {
    /// The error is why nothing could be checked.
    pub async fn check_subscriptions(self: &Arc<Self>) -> Result<Report, String> {
        log::info("[TWITCHEVENTS] Starting subscription health check", json!({}));
        let started = Instant::now();
        let conduit_id = self.twitch.conduit_id(false).await;
        let conduit_id =
            conduit_id.ok_or("No valid conduit ID available - health check cannot proceed")?;
        let bot_is_banned = self.twitch.bot_is_banned().await;
        if bot_is_banned {
            log::warn(
                "[TWITCHEVENTS] Bot is currently banned, will skip channel.chat.message \
                 subscriptions",
                json!({}),
            );
        }
        let deadline = self.load_for_repair().await?;
        let ids = self.account_ids().await.map_err(|error| error.to_string())?;
        if ids.is_empty() {
            return Err("No user accounts found - health check cannot proceed".to_owned());
        }

        let mut report = Report { users: ids.len(), ..Report::default() };
        let mut examples = vec![];
        let mut logged = Instant::now();
        for (index, chunk) in ids.chunks(CHUNK).enumerate() {
            let missing = self.missing(chunk, bot_is_banned, &mut report, &mut examples);
            if !missing.is_empty() {
                // Only allocated for gaps. Usually there are none.
                let repairs = missing.into_iter().map(async |(id, event)| {
                    (id, event, self.subscribe(&conduit_id, id, event, false).await)
                });
                for (id, event, result) in join_all(repairs).await {
                    report.add(id, event, result);
                }
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    break;
                }
            }
            if logged.elapsed() > LOG_EVERY {
                logged = Instant::now();
                let processed = index * CHUNK + chunk.len();
                log::info(
                    "[TWITCHEVENTS] Health check progress",
                    json!({
                        "criticalFixed": report.fixed,
                        "percent": percent(processed, ids.len()),
                        "processed": processed,
                        "timeElapsed": minutes(started.elapsed()),
                        "total": ids.len(),
                        "usersWithIssues": report.users_with_issues
                    }),
                );
            }
        }

        if !examples.is_empty() {
            let examples: Vec<_> = examples
                .iter()
                .map(|(id, events)| json!({ "missingTypes": events, "userId": id }))
                .collect();
            log::warn(
                "[TWITCHEVENTS] Users with missing critical subscriptions",
                json!({ "count": report.users_with_issues, "firstTen": examples }),
            );
        }
        let time = started.elapsed();
        log::info(
            "[TWITCHEVENTS] Health check completed",
            json!({
                "errorSummary": report.errors,
                "results": {
                    "criticalIssuesFixed": report.fixed,
                    "errorCount": report.errors.values().sum::<usize>(),
                    "totalFixed": report.fixed,
                    "totalUsers": report.users,
                    "usersWithIssues": report.users_with_issues
                },
                "timing": {
                    "averageTimePerUser":
                        format!("{:.3}s", time.as_secs_f64() / report.users as f64),
                    "totalTime": minutes(time)
                }
            }),
        );
        Ok(report)
    }

    /// Returns when to stop repairing, if the scan is incomplete. One that keeps failing must not
    /// leave subscriptions missing, so after a few failures the known part has to do.
    async fn load_for_repair(self: &Arc<Self>) -> Result<Option<Instant>, String> {
        let Err(error) = self.load_subscriptions().await else { return Ok(None) };
        let failed_scans = self.known().failed_scans;
        if failed_scans < FAILED_SCANS_BEFORE_PARTIAL_REPAIR {
            return Err(error.to_string());
        }
        log::warn(
            "[TWITCHEVENTS] Repairing from an incomplete subscription scan",
            json!({ "consecutiveFailures": failed_scans, "error": error.to_string() }),
        );
        Ok(Some(Instant::now() + PARTIAL_REPAIR_AT_MOST))
    }

    fn missing<'a>(
        &self,
        ids: &'a [Box<str>],
        bot_is_banned: bool,
        report: &mut Report,
        examples: &mut Vec<(&'a str, Vec<&'static str>)>,
    ) -> Vec<(&'a str, Event)> {
        let known = self.known();
        let mut missing = vec![];
        for id in ids {
            let before = missing.len();
            let conflicts = if known.scanned { None } else { known.conflicts.get(&**id) };
            for event in CRITICAL {
                let exists = known.subscriptions.has(id, event)
                    || conflicts.is_some_and(|conflicts| conflicts.contains(&event));
                if !exists && !(bot_is_banned && event == Event::CHAT) {
                    missing.push((&**id, event));
                }
            }
            if missing.len() > before {
                report.users_with_issues += 1;
                if examples.len() < EXAMPLES {
                    let events = missing[before..].iter().map(|(_, event)| event.name());
                    examples.push((id, events.collect()));
                }
            }
        }
        missing
    }
}

impl Report {
    fn add(&mut self, id: &str, event: Event, result: Result<Outcome, Error>) {
        let error = match result {
            Ok(Outcome::Unchanged) => return,
            Ok(Outcome::Created) => {
                self.fixed += 1;
                log::warn(
                    "[TWITCHEVENTS] Fixed critical missing subscription",
                    json!({ "type": event.name(), "userId": id }),
                );
                return;
            }
            Err(error) => error,
        };
        let text = error.to_string();
        let fields = json!({ "error": text, "type": event.name(), "userId": id });
        *self.errors.entry(text).or_default() += 1;
        let message = "[TWITCHEVENTS] Failed to fix critical subscription";
        if matches!(error, Error::MissingAuthorization(_)) {
            log::info(message, fields);
        } else {
            log::error(message, fields);
        }
    }
}
