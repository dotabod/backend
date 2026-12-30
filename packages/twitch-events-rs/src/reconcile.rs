//! Brings Twitch in line with the database after a start and keeps checking. Port of `index.ts`
//! and `subscribe-to-events.ts`.

use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use futures_util::future::join_all;
use serde_json::json;
use tokio::time::{interval, Instant, MissedTickBehavior};

use crate::{lock, minutes, percent, Events};

const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
/// How many channels are set up at the same time.
const CHUNK: usize = 30;
const LOG_EVERY_CHANNELS: usize = 200;
const LOG_EVERY_DELETIONS: usize = 500;
const LOG_EVERY: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Reconciliation {
    #[default]
    Pending,
    Running,
    Done,
}

impl Events {
    /// Reads what exists on Twitch, creates what is missing and deletes what nothing uses.
    pub async fn reconcile(self: &Arc<Self>) {
        *lock(&self.reconciliation) = Reconciliation::Running;
        let created = async {
            self.load_subscriptions().await.map_err(|error| error.to_string())?;
            self.subscribe_everyone().await
        };
        if let Err(error) = created.await {
            log::error(
                "[TWITCHEVENTS] Background reconciliation failed",
                json!({ "count": self.known().unused.len(), "error": error }),
            );
            *lock(&self.reconciliation) = Reconciliation::Pending;
            return;
        }
        *lock(&self.reconciliation) = Reconciliation::Done;
        self.delete_unused().await;
    }

    /// Repairs subscriptions every five minutes, which covers changes the database did not
    /// announce. A slow check delays the next one instead of overlapping with it.
    pub async fn keep_checking(self: &Arc<Self>) {
        let mut ticks = interval(CHECK_EVERY / self.speed);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // The first tick is immediate, and the start already reconciles.
        ticks.tick().await;
        loop {
            ticks.tick().await;
            if let Err(error) = self.check_subscriptions().await {
                log::error("[HEALTHCHECK] subscription scan failed", json!({ "error": error }));
            }
            // The scan at the start failed but a later one completed.
            let pending = *lock(&self.reconciliation) == Reconciliation::Pending;
            if pending && self.known().scanned {
                self.reconcile().await;
            }
        }
    }

    async fn subscribe_everyone(self: &Arc<Self>) -> Result<(), String> {
        log::info("[TWITCHEVENTS] Subscribing to events", json!({}));
        let conduit_id = self.twitch.conduit_id(false).await.ok_or("No conduit ID found")?;
        self.subscribe_to_authorization(&conduit_id).await;
        let ids = self.account_ids().await.map_err(|error| error.to_string())?;
        if ids.is_empty() {
            log::info("[TWITCHEVENTS] No accounts to subscribe to", json!({}));
            return Ok(());
        }
        log::info(
            "[TWITCHEVENTS] Starting subscription process",
            json!({ "rateLimit": self.limiter.status(), "total": ids.len() }),
        );

        let started = Instant::now();
        let mut processed = 0;
        let mut success = 0;
        for chunk in ids.chunks(CHUNK) {
            // Most channels are complete, so only gaps cost anything.
            let gaps: Vec<_> = {
                let known = self.known();
                chunk.iter().filter(|id| !known.subscriptions.has_all(id)).collect()
            };
            success += chunk.len() - gaps.len();
            let repairs = gaps.into_iter().map(|id| self.ensure_subscriptions(id));
            success += join_all(repairs).await.into_iter().filter(|done| *done).count();
            processed += chunk.len();
            if processed.is_multiple_of(LOG_EVERY_CHANNELS) || processed == ids.len() {
                log::info(
                    "[TWITCHEVENTS] Subscription progress",
                    json!({
                        "percent": percent(processed, ids.len()),
                        "processed": processed,
                        "rateLimit": self.limiter.status(),
                        "success": success,
                        "total": ids.len()
                    }),
                );
            }
        }
        log::info(
            "[TWITCHEVENTS] Subscription process completed",
            json!({
                "errorCount": ids.len() - success,
                "success": success,
                "timeElapsed": minutes(started.elapsed()),
                "total": ids.len()
            }),
        );
        Ok(())
    }

    async fn delete_unused(&self) {
        let unused = std::mem::take(&mut self.known().unused);
        let total = unused.len();
        log::info("[TWITCHEVENTS] Deleting old subscriptions", json!({ "count": total }));
        let started = Instant::now();
        let mut logged = started;
        for (index, id) in unused.iter().enumerate() {
            // One at a time leaves room for more urgent requests in between.
            if let Err(error) = self.limiter.run(self.twitch.delete_subscription(id)).await {
                log::error(
                    "[TWITCHEVENTS] Could not delete old subscriptions",
                    json!({ "count": total - index, "error": error.to_string() }),
                );
                return;
            }
            let completed = index + 1;
            if completed.is_multiple_of(LOG_EVERY_DELETIONS) || logged.elapsed() > LOG_EVERY {
                logged = Instant::now();
                log::info(
                    "[TWITCHEVENTS] Deletion progress",
                    json!({
                        "completed": completed,
                        "percent": percent(completed, total),
                        "rateLimit": self.limiter.status(),
                        "timeElapsed": minutes(started.elapsed()),
                        "total": total
                    }),
                );
            }
        }
        if total > 0 {
            log::info(
                "[TWITCHEVENTS] Deletion completed",
                json!({ "timeElapsed": minutes(started.elapsed()), "total": total }),
            );
        }
    }
}
