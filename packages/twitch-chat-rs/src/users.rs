//! Stores who is live and how users are called. Port of `online-event.ts`, `offline-event.ts`
//! and `update-user-event.ts`.

use std::sync::Arc;
use std::time::Duration;

use dotabod_common::database::Error;
use dotabod_common::{log, time, Object};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{lock, Chat};

/// A stream that is interrupted ends and starts again, so an end only counts if no start follows
/// within this time.
pub const OFFLINE_AFTER: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
struct Notification<T> {
    event: T,
}

#[derive(Deserialize)]
struct Online {
    broadcaster_user_id: String,
    started_at: String,
}

#[derive(Deserialize)]
struct Offline {
    broadcaster_user_id: String,
}

#[derive(Deserialize)]
struct User {
    user_id: String,
    #[serde(default)]
    user_login: String,
    #[serde(default)]
    user_name: String,
    #[serde(default)]
    email: String,
}

impl Chat {
    pub(crate) fn went_online(self: &Arc<Self>, payload: &str) -> serde_json::Result<()> {
        let Notification { event } = serde_json::from_str(payload)?;
        let Online { broadcaster_user_id: id, started_at } = event;
        log::info(&format!("{id} just went online"), json!({}));
        lock(&self.online).insert(id.clone());
        let chat = Arc::clone(self);
        tokio::spawn(async move {
            let changes = json!({
                "stream_online": true,
                "stream_start_date": started_at,
                "updated_at": time::iso(Timestamp::now())
            });
            match chat.update_user(&id, &changes).await {
                Ok(true) => log::info("updated online event", json!({ "twitchId": id })),
                Ok(false) => {
                    log::warn("No user found for Twitch account", json!({ "twitchId": id }));
                }
                Err(error) => log::error(
                    "Failed to update user online status",
                    json!({ "error": error.to_string(), "twitchId": id }),
                ),
            }
        });
        Ok(())
    }

    pub(crate) fn went_offline(self: &Arc<Self>, payload: &str) -> serde_json::Result<()> {
        let Notification { event } = serde_json::from_str(payload)?;
        let Offline { broadcaster_user_id: id } = event;
        log::info("received offline event", json!({ "twitchId": id }));
        let chat = Arc::clone(self);
        tokio::spawn(async move {
            chat.wait(OFFLINE_AFTER).await;
            if lock(&chat.online).contains(&id) {
                log::info("ignoring offline event for", json!({ "twitchId": id }));
                return;
            }
            let changes =
                json!({ "stream_online": false, "updated_at": time::iso(Timestamp::now()) });
            match chat.update_user(&id, &changes).await {
                Ok(true) => log::info("updated offline event", json!({ "twitchId": id })),
                Ok(false) => {
                    log::info("[TWITCHEVENTS] user not found", json!({ "twitchId": id }));
                }
                Err(error) => log::error(
                    "Failed to update user offline status",
                    json!({ "error": error.to_string(), "twitchId": id }),
                ),
            }
        });
        Ok(())
    }

    pub(crate) fn user_changed(self: &Arc<Self>, payload: &str) -> serde_json::Result<()> {
        let Notification { event } = serde_json::from_str(payload)?;
        let User { user_id: id, user_login, user_name, email } = event;
        log::info(&format!("{id} updateUserEvent"), json!({}));
        let changes = [("name", user_login), ("displayName", user_name), ("email", email)];
        let changes = changes.into_iter().filter(|(_, value)| !value.is_empty());
        let changes: Object = changes.map(|(key, value)| (key.to_owned(), value.into())).collect();
        let chat = Arc::clone(self);
        tokio::spawn(async move {
            match chat.update_user(&id, &changes.into()).await {
                Ok(true) => {}
                Ok(false) => {
                    log::info("[TWITCHEVENTS] user not found", json!({ "twitchId": id }));
                }
                Err(error) => log::error(
                    "updateUserEvent error",
                    json!({ "error": error.to_string(), "twitchId": id }),
                ),
            }
        });
        Ok(())
    }

    /// Returns whether the user exists.
    async fn update_user(&self, twitch_id: &str, changes: &Value) -> Result<bool, Error> {
        let account = format!("eq.{twitch_id}");
        let query = [
            ("select", "userId"),
            ("provider", "eq.twitch"),
            ("providerAccountId", account.as_str()),
        ];
        let rows = self.database.select("accounts", &query).await?;
        let user_id = rows.first().and_then(|row| row["userId"].as_str());
        let Some(user_id) = user_id.filter(|id| !id.is_empty()) else { return Ok(false) };
        let user = format!("eq.{user_id}");
        self.database.update("users", &[("id", &user)], changes).await?;
        Ok(true)
    }
}
