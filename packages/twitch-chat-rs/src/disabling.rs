//! Turns the bot off in channels that do not let it speak. Port of `disableUser`,
//! `disable-cache.ts` and `drop-reasons.ts`.

use std::time::Duration;

use dotabod_common::database::Error;
use dotabod_common::disable::{self, Reason};
use dotabod_common::log;
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::{lock, Chat};

pub const REMEMBER: Duration = Duration::from_secs(30);

/// Whether the bot stays silent until the streamer changes something. All other codes are about
/// one message or pass by themselves, and must not leave the bot off for good.
pub fn is_blocking(code: &str) -> bool {
    matches!(
        code,
        "banned_phone_alias"
            | "emote_only_mode"
            | "followers_only_mode"
            | "subs_only_mode"
            | "user_warned"
    )
}

/// Where the bot was just turned off. The other replies to these channels are held back, and the
/// same refusal does not turn it off again.
pub struct Disabling {
    window: Duration,
    last_id: u64,
    entries: Vec<Entry>,
}

struct Entry {
    id: u64,
    user_id: String,
    channel: String,
    code: String,
    at: Instant,
}

impl Disabling {
    pub fn new(window: Duration) -> Self {
        Self { window, last_id: 0, entries: Vec::new() }
    }

    fn contains(&self, channel: &str) -> bool {
        self.entries.iter().any(|it| it.channel == channel && it.at.elapsed() < self.window)
    }

    /// Returns an ID to cancel it with, or `None` if the same is already remembered.
    fn start(&mut self, user_id: &str, channel: &str, code: &str) -> Option<u64> {
        self.entries.retain(|entry| entry.at.elapsed() < self.window);
        if self.entries.iter().any(|it| it.user_id == user_id && it.code == code) {
            return None;
        }
        self.last_id += 1;
        self.entries.push(Entry {
            id: self.last_id,
            user_id: user_id.to_owned(),
            channel: channel.to_owned(),
            code: code.to_owned(),
            at: Instant::now(),
        });
        Some(self.last_id)
    }

    fn cancel(&mut self, id: u64) {
        self.entries.retain(|entry| entry.id != id);
    }

    /// Returns how many entries the user had.
    fn clear(&mut self, user_id: &str) -> usize {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.user_id != user_id);
        before - self.entries.len()
    }
}

impl Chat {
    pub(crate) fn is_disabling(&self, channel: &str) -> bool {
        lock(&self.disabling).contains(channel)
    }

    pub(crate) fn clear_disabling(&self, user_id: &str) {
        let cleared = lock(&self.disabling).clear(user_id);
        if cleared > 0 {
            log::info(
                "[DISABLE_CACHE] Cleared cache for user",
                json!({ "clearedKeys": cleared, "userId": user_id }),
            );
        }
    }

    pub(crate) async fn disable(&self, channel: &str, code: &str) {
        let fields = json!({ "dropReasonCode": code });
        let user_id = match self.in_time(self.owner(channel)).await {
            Ok(Ok(Some(user_id))) => user_id,
            Ok(_) => {
                log::error("Cannot disable chat after blocking rejection: no user found", fields);
                return;
            }
            Err(_) => {
                log::error("Twitch chat handler failed", json!({ "stage": "disable" }));
                return;
            }
        };
        let started = lock(&self.disabling).start(&user_id, channel, code);
        let Some(id) = started else {
            log::info(
                "[DISABLE_CACHE] Skipping duplicate disable call",
                json!({ "dropReason": code }),
            );
            return;
        };
        let reason = Reason::ChatPermissionDenied;
        let disabling = disable::disable(&self.database, &user_id, reason, explain(code));
        if let Ok(Ok(())) = self.in_time(disabling).await {
            log::info("Disabled chat after blocking rejection", fields);
        } else {
            // The next refusal tries again.
            lock(&self.disabling).cancel(id);
            log::error("Could not confirm chat disable after blocking rejection", fields);
        }
    }

    async fn owner(&self, channel: &str) -> Result<Option<String>, Error> {
        let account = format!("eq.{channel}");
        let query = [("select", "userId"), ("providerAccountId", account.as_str())];
        let rows = self.database.select("accounts", &query).await?;
        let [row] = rows.as_slice() else { return Ok(None) };
        Ok(row["userId"].as_str().filter(|id| !id.is_empty()).map(str::to_owned))
    }
}

/// What the dashboard shows. Twitch's own message is left out, because it can quote the chat.
fn explain(code: &str) -> Value {
    let description = code.replace('_', " ");
    let mut metadata = json!({ "drop_reason": code, "drop_reason_message": description });
    match code {
        "followers_only_mode" => {
            metadata["additional_info"] =
                "Bot is not a moderator and channel has followers-only mode enabled".into();
            metadata["permission_required"] = "moderator".into();
        }
        "user_warned" => {
            metadata["additional_info"] =
                "Bot account is currently warned and cannot send messages until warning is \
                 acknowledged"
                    .into();
            metadata["warning_status"] = "active".into();
        }
        _ => {
            metadata["additional_info"] =
                format!("Chat message blocked due to: {description}").into();
        }
    }
    metadata
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use tokio::time::advance;

    #[tokio::test(start_paused = true)]
    async fn holds_a_channel_back_for_thirty_seconds() {
        let mut disabling = Disabling::new(REMEMBER);
        assert!(disabling.start("user", "channel", "user_warned").is_some());
        advance(Duration::from_millis(29_999)).await;
        assert!(disabling.start("user", "channel", "user_warned").is_none());
        assert!(disabling.contains("channel") && !disabling.contains("other"));
        advance(Duration::from_millis(1)).await;
        assert!(!disabling.contains("channel"));
        assert!(disabling.start("user", "channel", "user_warned").is_some());
    }

    #[test]
    fn clears_only_the_given_user() {
        let mut disabling = Disabling::new(REMEMBER);
        for (user, code) in [("1", "user_warned"), ("1", "subs_only_mode"), ("12", "user_warned")] {
            disabling.start(user, user, code).unwrap();
        }
        assert_eq!(disabling.clear("1"), 2);
        assert!(!disabling.contains("1") && disabling.contains("12"));
        assert_eq!(disabling.clear("1"), 0);
    }

    #[test]
    fn an_old_failure_does_not_cancel_a_newer_entry() {
        let mut disabling = Disabling::new(REMEMBER);
        let old = disabling.start("user", "channel", "user_warned").unwrap();
        disabling.clear("user");
        disabling.start("user", "channel", "user_warned").unwrap();
        disabling.cancel(old);
        assert!(disabling.contains("channel"));
    }

    /// In production, timeouts and dropped messages once left 104 streamers without the bot.
    /// `rust-chat-cases.test.ts` checks the same codes against Node.
    #[test]
    fn only_lasting_refusals_are_blocking() {
        #[derive(Deserialize)]
        struct Cases {
            blocking: Vec<String>,
            passing: Vec<String>,
        }
        let cases: Cases = serde_json::from_str(include_str!("../data/cases.json")).unwrap();
        assert!(cases.blocking.iter().all(|code| is_blocking(code)));
        assert!(!cases.passing.iter().any(|code| is_blocking(code)));
    }
}
