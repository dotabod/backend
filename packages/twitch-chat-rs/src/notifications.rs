//! Handles the events that Twitch sends. Port of the handlers in `conduit-setup.ts`.

use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use serde::Deserialize;
use serde_json::json;
use serde_json::value::RawValue;

use crate::{lock, votes, Chat};

/// Twitch reports each lost subscription of a user, and once sent 8000 when the bot was banned.
pub const REVOKE_ONCE_IN: Duration = Duration::from_secs(3);

#[derive(Deserialize)]
struct Vote<'a> {
    #[serde(borrow)]
    subscription: ChannelSubscription<'a>,
    #[serde(borrow)]
    event: &'a RawValue,
}

#[derive(Deserialize)]
struct ChannelSubscription<'a> {
    #[serde(borrow)]
    condition: Channel<'a>,
}

#[derive(Deserialize)]
struct Channel<'a> {
    broadcaster_user_id: &'a str,
}

#[derive(Deserialize)]
struct Authorization<'a> {
    #[serde(borrow)]
    event: User<'a>,
}

#[derive(Deserialize)]
struct User<'a> {
    #[serde(default)]
    user_id: &'a str,
    user_login: Option<&'a str>,
}

#[derive(Deserialize)]
struct Revocation<'a> {
    #[serde(borrow)]
    subscription: Subscription<'a>,
    #[serde(borrow)]
    event: Option<User<'a>>,
}

#[derive(Deserialize)]
struct Subscription<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    status: Option<&'a str>,
    #[serde(borrow)]
    condition: Condition<'a>,
}

#[derive(Deserialize)]
struct Condition<'a> {
    #[serde(default)]
    broadcaster_user_id: &'a str,
    #[serde(default)]
    user_id: &'a str,
}

impl Chat {
    pub(crate) async fn notify(
        self: &Arc<Self>,
        event: &str,
        payload: &str,
    ) -> serde_json::Result<()> {
        match event {
            "channel.chat.message" => self.relay(payload).await,
            "stream.online" => self.went_online(payload),
            "stream.offline" => self.went_offline(payload),
            "user.update" => self.user_changed(payload),
            "user.authorization.grant" => self.granted(payload),
            "user.authorization.revoke" => self.revoked(payload),
            _ => self.relay_vote(event, payload).await,
        }
    }

    async fn relay_vote(&self, event: &str, payload: &str) -> serde_json::Result<()> {
        let Some(name) = votes::overlay_name(event).filter(|_| self.has_clients()) else {
            return Ok(());
        };
        let Vote { subscription, event: data } = serde_json::from_str(payload)?;
        let channel = subscription.condition.broadcaster_user_id;
        self.emit("event", &(name, channel, votes::read(event, data.get())?)).await;
        Ok(())
    }

    fn granted(&self, payload: &str) -> serde_json::Result<()> {
        let Authorization { event: User { user_id, user_login } } = serde_json::from_str(payload)?;
        if user_id == self.twitch.bot_id() {
            log::info("Bot was granted!", json!({}));
            self.twitch.set_bot_banned(false);
        }
        if !user_id.is_empty() {
            log::info(
                "Authorization granted for user",
                json!({ "userId": user_id, "username": user_login }),
            );
            self.events.emit("grant", [json!(user_id)]);
        }
        Ok(())
    }

    fn revoked(&self, payload: &str) -> serde_json::Result<()> {
        let Authorization { event: User { user_id, .. } } = serde_json::from_str(payload)?;
        if user_id == self.twitch.bot_id() {
            log::info("Bot was revoked in user.authorization.revoke!", json!({}));
            self.twitch.set_bot_banned(true);
        }
        if !user_id.is_empty() {
            log::info("Revocation for user.authorization.revoke", json!({ "userId": user_id }));
            self.events.emit("revoke", [json!(user_id)]);
        }
        Ok(())
    }

    /// Twitch ended a subscription, such as after a ban or a password change.
    pub(crate) fn revoke_subscription(&self, payload: &str) -> serde_json::Result<()> {
        let Revocation { subscription, event } = serde_json::from_str(payload)?;
        let Subscription { kind, status, condition } = subscription;
        // Chat subscriptions name the bot as the user, so the channel comes first.
        let ids = [
            condition.broadcaster_user_id,
            event.map_or("", |event| event.user_id),
            condition.user_id,
        ];
        let user_id = ids.into_iter().find(|id| !id.is_empty());
        log::info(
            "[TWITCHEVENTS] Revocation",
            json!({ "status": status, "type": kind, "userId": user_id }),
        );
        let Some(user_id) = user_id else { return Ok(()) };

        let bot = self.twitch.bot_id();
        let is_chat = kind == "channel.chat.message";
        if is_chat && condition.user_id == bot && condition.broadcaster_user_id == bot {
            log::info("Bot was banned by Twitch! Checked the in-memory bot status", json!({}));
            self.twitch.set_bot_banned(true);
            self.events.emit("revoke", [json!(bot)]);
            return Ok(());
        }
        if !lock(&self.revoked).accept(user_id.to_owned()) {
            return Ok(());
        }
        if is_chat {
            log::info("Bot was banned by Twitch! isOnlyChatMessage", json!({}));
            self.twitch.set_bot_banned(true);
        } else {
            self.events.emit("revoke", [json!(user_id)]);
        }
        Ok(())
    }
}
