//! Reacts to accounts and users that change in the database. Port of `watcher.ts`.

use std::sync::Arc;

use dotabod_common::disable::{enable, Reason};
use dotabod_common::realtime::{Change, Kind, Subscription};
use dotabod_common::{log, Object};
use serde_json::json;

use crate::{accounts, Events};

/// The changes that `handle_change` wants.
pub const CHANGES: [Subscription<'static>; 4] =
    [("INSERT", "accounts"), ("UPDATE", "accounts"), ("DELETE", "accounts"), ("UPDATE", "users")];

fn text<'a>(row: &'a Object, column: &str) -> &'a str {
    row.get(column).and_then(|value| value.as_str()).unwrap_or_default()
}

fn flag(row: &Object, column: &str) -> Option<bool> {
    row.get(column)?.as_bool()
}

impl Events {
    pub async fn handle_change(self: &Arc<Self>, change: Change) {
        let Change { kind, table, new, old } = &change;
        match (table.as_str(), kind) {
            ("accounts", Kind::Insert) => self.account_added(new).await,
            ("accounts", Kind::Update) => self.account_changed(new, old).await,
            ("accounts", Kind::Delete) => self.account_deleted(old).await,
            ("users", Kind::Update) => self.user_changed(new, old).await,
            _ => {}
        }
    }

    async fn account_added(self: &Arc<Self>, account: &Object) {
        if text(account, "provider") != "twitch" {
            return;
        }
        let twitch_id = text(account, "providerAccountId");
        log::info(
            "[WATCHER] INSERT accounts → onboarding new user",
            json!({ "providerAccountId": twitch_id }),
        );
        if let Err(error) = self.set_up_user(twitch_id, true).await {
            log::error(
                "[WATCHER] INSERT handleNewUser failed",
                json!({ "error": error.to_string(), "providerAccountId": twitch_id }),
            );
        }
    }

    /// Only matters when a streamer signed in again after they had to.
    async fn account_changed(self: &Arc<Self>, account: &Object, old: &Object) {
        if text(account, "provider") != "twitch"
            || flag(old, "requires_refresh") != Some(true)
            || flag(account, "requires_refresh") != Some(false)
        {
            return;
        }
        let twitch_id = text(account, "providerAccountId");
        if twitch_id == self.twitch.bot_id() {
            log::info("[WATCHER] Bot no longer banned, clearing status", json!({}));
            self.twitch.set_bot_banned(false);
        }
        log::info(
            "[WATCHER] Refresh token cleared, re-subscribing events",
            json!({ "providerAccountId": twitch_id }),
        );
        match self.set_up_user(twitch_id, true).await {
            Ok(()) => self.lift_revoked(text(account, "userId")).await,
            Err(error) => log::error(
                "[WATCHER] UPDATE handleNewUser failed",
                json!({ "error": error.to_string(), "providerAccountId": twitch_id }),
            ),
        }
    }

    /// Losing access turned the bot off, and the dashboard told the streamer to sign in again.
    /// Turned off for any other reason, it stays off.
    async fn lift_revoked(&self, user_id: &str) {
        let saved = self.disabled(user_id).await.unwrap_or_default();
        if accounts::is(saved.as_ref(), Reason::TokenRevoked) {
            log::info(
                "[WATCHER] Reauthorized, lifting TOKEN_REVOKED disable",
                json!({ "userId": user_id }),
            );
            enable(self.database(), user_id, Some(Reason::TokenRevoked), true).await;
        }
    }

    async fn account_deleted(&self, account: &Object) {
        let twitch_id = text(account, "providerAccountId");
        if text(account, "provider") == "twitch" && !twitch_id.is_empty() {
            log::info(
                "[WATCHER] Account deleted, stopping subscriptions",
                json!({ "providerAccountId": twitch_id }),
            );
            self.stop_subscriptions(twitch_id).await;
        }
    }

    async fn user_changed(self: &Arc<Self>, user: &Object, old: &Object) {
        let user_id = text(user, "id");
        let banned = text(old, "banned_at").is_empty() && !text(user, "banned_at").is_empty();
        let changed = |column| old.get(column) != user.get(column);
        if !banned && !changed("name") && !changed("displayName") {
            return;
        }
        let (missing, failed) = if banned {
            (
                "[WATCHER] ban: no twitch account row for user",
                "[WATCHER] ban: provider lookup failed",
            )
        } else {
            log::info(
                "[WATCHER] User renamed",
                json!({
                    "newDisplayName": text(user, "displayName"),
                    "newName": text(user, "name"),
                    "oldDisplayName": text(old, "displayName"),
                    "oldName": text(old, "name"),
                    "userId": user_id
                }),
            );
            (
                "[WATCHER] User renamed but no twitch account row found",
                "[WATCHER] DB error during user rename lookup",
            )
        };
        let twitch_id = match self.twitch_id(user_id).await {
            Ok(Some(twitch_id)) => twitch_id,
            Ok(None) => {
                log::warn(missing, json!({ "userId": user_id }));
                return;
            }
            Err(error) => {
                log::error(failed, json!({ "error": error.to_string(), "userId": user_id }));
                return;
            }
        };
        if banned {
            log::info(
                "[WATCHER] User banned, stopping subscriptions",
                json!({ "providerAccountId": twitch_id, "userId": user_id }),
            );
            self.stop_subscriptions(&twitch_id).await;
        } else {
            // Fetches both names from Twitch. Subscriptions use the ID, which stays the same.
            // Without subscribing this cannot fail.
            let _ = self.set_up_user(&twitch_id, false).await;
        }
    }
}
