//! What happens when a streamer removes Dotabod's access. Port of `revoke-event.ts`.

use std::sync::Arc;
use std::time::Duration;

use dotabod_common::disable::{disable, Reason};
use dotabod_common::{log, time};
use futures_util::future::join_all;
use jiff::Timestamp;
use serde_json::json;

use crate::{lock, Events};

/// Twitch reports each lost subscription on its own.
const SETTLE: Duration = Duration::from_secs(3);

impl Events {
    /// Revokes a streamer soon. Calling this again in the meantime starts the wait anew.
    pub(crate) fn revoke(self: &Arc<Self>, twitch_id: &str) {
        if twitch_id == self.twitch.bot_id() {
            log::info("Bot was revoked by Twitch in events!", json!({}));
            self.twitch.set_bot_banned(true);
        }
        let events = Arc::clone(self);
        let id = twitch_id.to_owned();
        let mut revokes = lock(&self.revokes);
        let task = tokio::spawn(async move {
            events.wait(SETTLE).await;
            lock(&events.revokes).remove(&id);
            events.revoke_now(&id).await;
        });
        if let Some(previous) = revokes.insert(twitch_id.to_owned(), task.abort_handle()) {
            previous.abort();
        }
    }

    async fn revoke_now(&self, twitch_id: &str) {
        log::info(&format!("{twitch_id} revoke executing after debounce"), json!({}));
        self.stop_subscriptions(twitch_id).await;
        let id = format!("eq.{twitch_id}");
        let query = [("provider", "eq.twitch"), ("providerAccountId", id.as_str())];
        let changes =
            json!({ "requires_refresh": true, "updated_at": time::iso(Timestamp::now()) });
        if let Err(error) = self.database.update("accounts", &query, &changes).await {
            log::error(
                "[TWITCHEVENTS] Could not mark a revoked account",
                json!({ "error": error.to_string(), "twitchId": twitch_id }),
            );
        }
        self.disable_channel(twitch_id).await;
    }

    /// Deletes all subscriptions of a streamer.
    pub(crate) async fn stop_subscriptions(&self, twitch_id: &str) {
        let ids = {
            let mut known = self.known();
            known.conflicts.remove(twitch_id);
            known.subscriptions.ids(twitch_id)
        };
        join_all(ids.iter().map(async |id| {
            if let Err(error) = self.twitch.delete_subscription(id).await {
                log::info(
                    "[TWITCHEVENTS] could not delete subscription",
                    json!({ "error": error.to_string(), "id": id }),
                );
            }
        }))
        .await;
        // Only now, because creating one that is about to be deleted fails with a conflict.
        self.known().subscriptions.remove(twitch_id);
    }

    /// Keeps the streamer's Steam accounts. Twitch also revokes on routine events such as a new
    /// password, and deleting the rows lost their MMR and leaderboard rank.
    async fn disable_channel(&self, twitch_id: &str) {
        let fields = || json!({ "twitchId": twitch_id });
        let user_id = self.user_id(twitch_id).await.unwrap_or_default();
        let Some(user_id) = user_id else {
            log::info("twitch-events Failed to find user", fields());
            return;
        };
        match self.disabled(&user_id).await {
            Err(_) => log::info("twitch-events Failed to find settings", fields()),
            Ok(Some(_)) => log::info("twitch-events User already disabled", fields()),
            Ok(None) => {
                log::info("twitch-events Disabling user", fields());
                let metadata = json!({
                    "additional_info": "User revoked app permissions on Twitch",
                    "requires_reauth": true
                });
                // The failure is already logged.
                let _ = disable(&self.database, &user_id, Reason::TokenRevoked, metadata).await;
            }
        }
    }
}
