//! Sets up new and returning streamers. Port of `handle-new-user.ts`,
//! `init-user-subscriptions.ts` and `ensure-bot-is-moderator.ts`.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::disable::{disable, Reason};
use dotabod_common::{database, log, time};
use jiff::Timestamp;
use serde_json::json;

use crate::event::Event;
use crate::subscribe::Error;
use crate::Events;

/// A new row can reach the database we read from a little later.
const LOOK_AGAIN_AFTER: Duration = Duration::from_secs(1);
const CRITICAL_ATTEMPTS: u32 = 3;

/// The bot cannot work for the streamer yet. The reason is already logged.
#[derive(Debug, PartialEq)]
pub struct CriticalSubscriptionFailed;

impl fmt::Display for CriticalSubscriptionFailed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a critical subscription failed")
    }
}

#[derive(PartialEq)]
enum Moderator {
    Yes,
    Banned,
    Unknown,
}

impl Events {
    /// Updates the streamer's name and stream state, and also creates missing subscriptions if
    /// `subscribe` is set.
    pub async fn set_up_user(
        self: &Arc<Self>,
        twitch_id: &str,
        subscribe: bool,
    ) -> Result<(), CriticalSubscriptionFailed> {
        log::info(
            "[TWITCHEVENTS] New user, let's get their info",
            json!({ "providerAccountId": twitch_id }),
        );
        if twitch_id.is_empty() {
            log::warn("[TWITCHEVENTS] handleNewUser called without providerAccountId", json!({}));
            return Ok(());
        }
        let is_banned = self.update_profile(twitch_id).await.unwrap_or_else(|error| {
            log::error(
                "[TWITCHEVENTS] handleNewUser: profile update failed",
                json!({ "error": error, "providerAccountId": twitch_id }),
            );
            false
        });
        if is_banned || !subscribe || self.ensure_subscriptions(twitch_id).await {
            Ok(())
        } else {
            Err(CriticalSubscriptionFailed)
        }
    }

    /// Returns whether the user is banned from Dotabod, and then changes nothing.
    async fn update_profile(&self, twitch_id: &str) -> Result<bool, String> {
        let text = |error: &dyn fmt::Display| error.to_string();
        let mut user_id = self.user_id(twitch_id).await;
        if !matches!(user_id, Ok(Some(_))) {
            self.wait(LOOK_AGAIN_AFTER).await;
            user_id = self.user_id(twitch_id).await;
        }
        let Some(user_id) = user_id.map_err(|error| text(&error))? else {
            log::error(
                "[TWITCHEVENTS] handleNewUser: no accounts row after retry",
                json!({ "providerAccountId": twitch_id }),
            );
            return Ok(false);
        };
        if self.is_banned(twitch_id, &user_id).await {
            return Ok(true);
        }

        let stream = self.twitch.stream(twitch_id).await.map_err(|error| text(&error))?;
        let user = self.twitch.user_by_id(twitch_id).await.map_err(|error| text(&error))?;
        let mut changes = json!({});
        if let Some(user) = user {
            for (key, value) in [("displayName", user.display_name), ("name", user.login)] {
                if !value.is_empty() {
                    changes[key] = value.into();
                }
            }
        }
        if let Some(stream) = stream {
            changes["stream_online"] = true.into();
            changes["stream_start_date"] = time::iso(stream.started_at).into();
        }
        if changes.as_object().is_some_and(|changes| !changes.is_empty()) {
            let id = format!("eq.{user_id}");
            let updated = self.database.update("users", &[("id", &id)], &changes).await;
            updated.map_err(|error| text(&error))?;
        }
        Ok(false)
    }

    async fn is_banned(&self, twitch_id: &str, user_id: &str) -> bool {
        let id = format!("eq.{user_id}");
        let query = [("select", "banned_at"), ("id", id.as_str())];
        let problem = match self.database.select("users", &query).await {
            Ok(rows) if rows.is_empty() => "no user".to_owned(),
            Ok(rows) => {
                let banned = rows[0]["banned_at"].as_str().is_some_and(|at| !at.is_empty());
                if banned {
                    log::info(
                        "[TWITCHEVENTS] handleNewUser: skipping banned user",
                        json!({ "providerAccountId": twitch_id, "userId": user_id }),
                    );
                }
                return banned;
            }
            Err(error) => error.to_string(),
        };
        log::error(
            "[TWITCHEVENTS] handleNewUser: ban check failed",
            json!({ "error": problem, "providerAccountId": twitch_id, "userId": user_id }),
        );
        false
    }

    /// Creates the subscriptions a streamer lacks. Returns whether all critical ones exist, except
    /// for chat where the bot is banned.
    pub(crate) async fn ensure_subscriptions(self: &Arc<Self>, twitch_id: &str) -> bool {
        // The usual case after a restart needs neither a bot lookup nor a moderator check.
        if self.known().subscriptions.has_all(twitch_id) {
            return true;
        }
        let bot_is_banned = self.twitch.bot_is_banned().await;
        let mut missing: Vec<Event> = {
            let known = self.known();
            let is_missing = |event: &Event| !known.subscriptions.has(twitch_id, *event);
            Event::REQUIRED.into_iter().filter(is_missing).collect()
        };
        let is_new = missing.len() == Event::REQUIRED.len();

        // As a moderator the bot may read the chat even if the streamer did not grant
        // channel:bot. This also notices a bot that is banned in the channel, for which Twitch
        // would otherwise answer 403 and get the streamer revoked.
        let mut banned_in_channel = false;
        if missing.contains(&Event::CHAT) && !bot_is_banned {
            banned_in_channel = self.make_bot_moderator(twitch_id).await == Moderator::Banned;
            if banned_in_channel {
                self.record_ban(twitch_id).await;
            }
        }
        if bot_is_banned || banned_in_channel {
            missing.retain(|event| *event != Event::CHAT);
        }
        if missing.is_empty() {
            return true;
        }

        let Some(conduit_id) = self.twitch.conduit_id(false).await else {
            log::error(
                "[TWITCHEVENTS] Missing conduit ID for subscription",
                json!({ "providerAccountId": twitch_id }),
            );
            return false;
        };
        let [mut critical_failed, mut critical_success, mut failed, mut success] = [0_u32; 4];
        // `REQUIRED` starts with the critical ones.
        for event in &missing {
            let result = self.subscribe_patiently(&conduit_id, twitch_id, *event).await;
            let count = if result.is_ok() {
                critical_success += u32::from(event.is_critical());
                &mut success
            } else {
                critical_failed += u32::from(event.is_critical());
                &mut failed
            };
            *count += 1;
            // The streamer is about to lose all subscriptions. One created after that would stay.
            if matches!(result, Err(Error::MissingAuthorization(_))) {
                break;
            }
        }
        let message = if is_new {
            "[TWITCHEVENTS] Initial subscription setup"
        } else {
            "[TWITCHEVENTS] Fixed missing subscriptions"
        };
        log::info(
            message,
            json!({
                "botBannedInChannel": banned_in_channel,
                "criticalFailed": critical_failed,
                "criticalSuccess": critical_success,
                "failed": failed,
                "providerAccountId": twitch_id,
                "success": success,
                "total": missing.len()
            }),
        );
        critical_failed == 0
    }

    /// Tries critical subscriptions again after hitting the rate limit. An error is already logged.
    async fn subscribe_patiently(
        self: &Arc<Self>,
        conduit_id: &str,
        twitch_id: &str,
        event: Event,
    ) -> Result<(), Error> {
        let mut attempt = 1;
        let error = loop {
            match self.subscribe(conduit_id, twitch_id, event, attempt > 1).await {
                Ok(_) => {
                    if attempt > 1 {
                        log::info(
                            "[TWITCHEVENTS] Subscription succeeded after retry",
                            json!({
                                "attempt": attempt,
                                "providerAccountId": twitch_id,
                                "type": event.name()
                            }),
                        );
                    }
                    return Ok(());
                }
                Err(Error::RateLimited) if event.is_critical() && attempt < CRITICAL_ATTEMPTS => {
                    self.wait(Duration::from_secs(1) * attempt).await;
                    attempt += 1;
                }
                Err(error) => break error,
            }
        };
        let fields = json!({
            "error": error.to_string(), "providerAccountId": twitch_id, "type": event.name()
        });
        let critical = "[TWITCHEVENTS] Failed to create critical subscription after retries";
        match &error {
            _ if !event.is_critical() => {
                log::warn("[TWITCHEVENTS] Failed to create non-critical subscription", fields);
            }
            Error::MissingAuthorization(_) => log::info(critical, fields),
            _ => log::error(critical, fields),
        }
        Err(error)
    }

    async fn make_bot_moderator(&self, twitch_id: &str) -> Moderator {
        let fields = || json!({ "broadcasterId": twitch_id });
        // Reconnecting can grant new scopes while the old token is still in memory.
        let mut result = self.twitch.reload(twitch_id).await;
        if result.is_ok() {
            log::info("[TWITCHEVENTS] Adding bot as moderator", fields());
            result = self.twitch.add_moderator(twitch_id, self.twitch.bot_id()).await;
        }
        // Nothing else in this service acts as the streamer.
        self.twitch.forget(twitch_id);
        match result {
            Ok(()) => Moderator::Yes,
            Err(error) if error.message().contains("user is already a mod") => Moderator::Yes,
            Err(error) if error.message().contains("user is banned") => {
                log::warn(
                    "[TWITCHEVENTS] Bot is banned in channel, cannot add as moderator",
                    fields(),
                );
                Moderator::Banned
            }
            Err(error) => {
                let mut fields = fields();
                fields["error"] = error.to_string().into();
                log::error("[TWITCHEVENTS] Error ensuring bot is moderator", fields);
                Moderator::Unknown
            }
        }
    }

    /// Tells the streamer why the bot is silent, once.
    async fn record_ban(&self, twitch_id: &str) {
        let look_up = async {
            let Some(user_id) = self.user_id(twitch_id).await? else { return Ok(None) };
            let reason = self.disabled(&user_id).await?;
            let is_new = reason.as_deref() != Some(Reason::BotBanned.as_str());
            Ok::<_, database::Error>(is_new.then_some(user_id))
        };
        match look_up.await {
            Ok(None) => {}
            Ok(Some(user_id)) => {
                let metadata = json!({
                    "additional_info": "Bot is banned in broadcaster chat",
                    "ban_detected_at": time::iso(Timestamp::now())
                });
                // The failure is already logged.
                let _ = disable(&self.database, &user_id, Reason::BotBanned, metadata).await;
            }
            Err(error) => log::warn(
                "[TWITCHEVENTS] Failed to record BOT_BANNED disable reason",
                json!({ "error": error.to_string(), "providerAccountId": twitch_id }),
            ),
        }
    }
}
