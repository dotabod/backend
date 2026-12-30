//! Applies live database changes to the streamers in memory. Port of `watcher.ts`.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;

use dotabod_common::database::Database;
use dotabod_common::i18n::I18n;
use dotabod_common::realtime::{Change, Kind, Subscription as Listen};
use dotabod_common::{log, time, Object};
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::blocked_tokens::BlockedTokens;
use crate::settings::Subscription;
use crate::streamer::{SteamAccount, Streamer};
use crate::{scheduled, setup_signals};

/// Deleted subscriptions need `REPLICA IDENTITY FULL` on their table to arrive complete.
pub const LISTEN: [Listen<'static>; 10] = [
    ("DELETE", "users"),
    ("INSERT", "subscriptions"),
    ("UPDATE", "subscriptions"),
    ("DELETE", "subscriptions"),
    ("UPDATE", "accounts"),
    ("UPDATE", "users"),
    ("INSERT", "gift_subscriptions"),
    ("*", "settings"),
    ("INSERT", "win_loss_adjustments"),
    ("*", "steam_accounts"),
];

/// The parts of a user row that are only copied.
pub struct Profile<'a> {
    pub name: &'a str,
    pub locale: &'a str,
    pub beta_tester: bool,
    pub stream_started: Option<Timestamp>,
}

/// The streamers in memory. Without one for the token, nothing happens.
pub trait Streamers: Send + Sync + 'static {
    fn edit<T>(&self, token: &str, edit: impl FnOnce(&mut Streamer) -> T) -> Option<T>;
    fn is_online(&self, token: &str) -> bool;
    fn set_online(&self, token: &str, online: bool);
    fn set_profile(&self, token: &str, profile: Profile<'_>);
    fn set_scope(&self, token: &str, scope: &str);

    /// Drops the streamer and their match state. Leaves the blocked tokens alone, because only
    /// the caller knows whether the user may come back.
    fn forget(&self, token: &str) -> impl Future<Output = ()> + Send;

    /// Reads the user's Twitch tokens again.
    fn reload_tokens(&self, twitch_id: &str) -> impl Future<Output = ()> + Send;

    /// Turns the bot off or on and says so. Loads the streamer if needed.
    fn toggle(&self, token: &str, disabled: bool) -> impl Future<Output = ()> + Send;

    /// Has the chat service look again whether the bot may write.
    fn clear_disabled(&self, token: &str);

    /// Sends the win/loss record. `adjusted` means it was corrected by hand.
    fn send_record(&self, token: &str, adjusted: bool);
    fn send_medal(&self, token: &str);
    fn send_refresh(&self, token: &str, what: &str);
    fn say(&self, token: &str, text: &str);
    fn translations(&self) -> Arc<I18n>;
}

pub struct Watcher<S> {
    pub streamers: Arc<S>,
    pub database: Arc<Database>,
    pub blocked: Arc<BlockedTokens>,
}

/// Runs as long as changes can arrive.
pub async fn run<S: Streamers>(watcher: Arc<Watcher<S>>, mut changes: UnboundedReceiver<Change>) {
    while let Some(change) = changes.recv().await {
        let watcher = Arc::clone(&watcher);
        // Tasks start in order, and a slow answer for one user does not hold up a ban.
        tokio::spawn(async move { watcher.apply(change).await });
    }
}

fn text<'a>(row: &'a Object, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn is_set(row: &Object, key: &str, expected: bool) -> bool {
    row.get(key).and_then(Value::as_bool) == Some(expected)
}

/// As JavaScript decides it. Older rows hold more than `true` and `false`.
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn read_subscription(row: &Object) -> Subscription {
    Subscription {
        id: text(row, "id").to_owned(),
        is_gift: is_set(row, "isGift", true),
        status: text(row, "status").to_owned(),
        tier: text(row, "tier").to_owned(),
    }
}

impl<S: Streamers> Watcher<S> {
    pub async fn apply(&self, change: Change) {
        let Change { kind, table, new, old } = &change;
        match (table.as_str(), kind) {
            ("users", Kind::Delete) => self.user_deleted(text(old, "id")).await,
            ("users", Kind::Update) => self.user_updated(new, old).await,
            ("subscriptions", Kind::Insert) => {
                let subscription = read_subscription(new);
                if subscription.is_active() {
                    self.set_subscription(text(new, "userId"), Some(subscription));
                }
            }
            ("subscriptions", Kind::Update) => self.subscription_updated(new).await,
            ("subscriptions", Kind::Delete) => {
                self.subscription_ended(text(old, "userId"), text(old, "id")).await;
            }
            ("accounts", Kind::Update) => self.account_updated(new, old).await,
            ("gift_subscriptions", Kind::Insert) => self.gift_received(new).await,
            ("settings", Kind::Insert | Kind::Update) => self.setting_changed(new).await,
            ("win_loss_adjustments", Kind::Insert) => {
                self.streamers.send_record(text(new, "user_id"), true);
            }
            ("steam_accounts", _) => self.steam_account_changed(*kind, new, old).await,
            _ => {}
        }
    }

    fn twitch_id(&self, token: &str) -> Option<String> {
        self.streamers.edit(token, |streamer| streamer.twitch_id.clone())
    }

    async fn user_deleted(&self, token: &str) {
        log::info("Removing user", json!({ "old": { "id": token } }));
        let loaded = |streamer: &mut Streamer| (streamer.name.clone(), streamer.twitch_id.clone());
        if let Some((name, twitch_id)) = self.streamers.edit(token, loaded) {
            log::info("[WATCHER USER] Deleting user", json!({ "name": name }));
            self.streamers.forget(token).await;
            // They may sign up again.
            self.blocked.unblock(token);
            self.blocked.unblock(&twitch_id);
        }
    }

    async fn user_updated(&self, new: &Object, old: &Object) {
        let token = text(new, "id");
        let is_banned = !text(new, "banned_at").is_empty();
        let was_banned = !text(old, "banned_at").is_empty();
        if is_banned && !was_banned {
            let twitch_id = self.twitch_id(token);
            if twitch_id.is_some() {
                log::info("[WATCHER USER] Banning user", json!({ "name": text(new, "name") }));
                self.streamers.forget(token).await;
            }
            self.blocked.block(token);
            self.blocked.block(&twitch_id.unwrap_or_default());
            return;
        }
        if was_banned && !is_banned {
            self.blocked.unblock(token);
            self.blocked.unblock(&self.twitch_id(token).unwrap_or_default());
            log::info("[WATCHER USER] Unbanning user", json!({ "userId": token }));
            return;
        }
        if self.twitch_id(token).is_none() {
            return;
        }
        let name = text(new, "name");
        let profile = Profile {
            name,
            locale: text(new, "locale"),
            beta_tester: is_set(new, "beta_tester", true),
            stream_started: time::parse(text(new, "stream_start_date")),
        };
        self.streamers.set_profile(token, profile);
        let online = is_set(new, "stream_online", true);
        self.streamers.set_online(token, online);
        if online != is_set(old, "stream_online", true) {
            self.streamers.send_refresh(token, "mutate");
            if !online {
                return;
            }
            let say = |text: &str| self.streamers.say(token, text);
            scheduled::deliver(&self.database, token, name, say).await;
            self.streamers.send_record(token, false);
        }
        let mmr = new.get("mmr").and_then(Value::as_f64).unwrap_or_default();
        // Zero means unknown. The account they play on may have another rating in memory.
        if mmr == 0.0 || old.get("mmr").and_then(Value::as_f64) == Some(mmr) {
            return;
        }
        let set = |streamer: &mut Streamer| std::mem::replace(&mut streamer.mmr, mmr) != mmr;
        if self.streamers.edit(token, set) == Some(true) && online {
            let fields = json!({ "mmr": mmr, "name": name });
            log::info("[WATCHER MMR] Sending mmr to socket", fields);
            self.streamers.send_medal(token);
        }
    }

    fn set_subscription(&self, token: &str, subscription: Option<Subscription>) {
        self.streamers.edit(token, |streamer| streamer.subscription = subscription);
    }

    async fn subscription_updated(&self, new: &Object) {
        let subscription = read_subscription(new);
        if subscription.is_active() {
            self.set_subscription(text(new, "userId"), Some(subscription));
        } else {
            self.subscription_ended(text(new, "userId"), &subscription.id).await;
        }
    }

    /// Falls back to another active subscription if the ended one was in use.
    async fn subscription_ended(&self, token: &str, id: &str) {
        let is_used = |streamer: &mut Streamer| {
            streamer.subscription.as_ref().is_some_and(|current| current.id == id)
        };
        if id.is_empty() || self.streamers.edit(token, is_used) != Some(true) {
            return;
        }
        let (user, ended) = (format!("eq.{token}"), format!("neq.{id}"));
        let query = [
            ("select", "id,isGift,status,tier"),
            ("userId", user.as_str()),
            ("id", ended.as_str()),
            ("isGift", "neq.true"),
            ("status", "in.(ACTIVE,TRIALING)"),
            ("order", "transactionType.desc"),
            ("limit", "1"),
        ];
        let others = self.database.select("subscriptions", &query).await.unwrap_or_default();
        let other = others.first().and_then(Value::as_object).map(read_subscription);
        self.set_subscription(token, other);
    }

    async fn account_updated(&self, new: &Object, old: &Object) {
        let (token, twitch_id) = (text(new, "userId"), text(new, "providerAccountId"));
        let is_loaded = self.twitch_id(token).is_some();
        let has_to_sign_in = is_set(new, "requires_refresh", true);
        if has_to_sign_in && is_set(old, "requires_refresh", false) {
            if is_loaded {
                self.streamers.forget(token).await;
            }
            self.blocked.block(token);
            self.blocked.block(twitch_id);
            return;
        }
        let signed_in =
            is_set(new, "requires_refresh", false) && is_set(old, "requires_refresh", true);
        let changed = |key: &str| new.get(key) != old.get(key);
        if is_loaded && (signed_in || changed("scope") || changed("access_token")) {
            self.streamers.set_scope(token, text(new, "scope"));
            self.streamers.reload_tokens(twitch_id).await;
        }
        if signed_in {
            self.blocked.unblock(token);
            self.blocked.unblock(twitch_id);
            let fields = json!({ "twitchId": twitch_id });
            log::info("[WATCHER ACCOUNT] Refreshing account", fields);
            if self.twitch_id(token).is_some() {
                self.streamers.forget(token).await;
            }
        }
    }

    async fn setting_changed(&self, new: &Object) {
        let (token, key) = (text(new, "userId"), text(new, "key"));
        if token.is_empty() || key.is_empty() || setup_signals::KEYS.contains(&key) {
            return;
        }
        let value = new.get("value").cloned().unwrap_or_default();
        let is_loaded = self.twitch_id(token).is_some();
        if key == "commandDisable" {
            if value == json!(false) {
                self.streamers.clear_disabled(token);
            }
            // After a restart a streamer who switched the bot off is not loaded.
            self.streamers.toggle(token, is_truthy(&value)).await;
        }
        if !is_loaded {
            return;
        }
        self.streamers.edit(token, |streamer| streamer.update_setting(key, value));
        if matches!(key, "wlStatsDays" | "wlStatsStartDate") {
            self.streamers.send_record(token, false);
        }
        // Also while offline, because they may be testing their overlay.
        self.streamers.send_refresh(token, key);
    }

    async fn steam_account_changed(&self, kind: Kind, new: &Object, old: &Object) {
        let sharing = |row: &Object| -> BTreeSet<String> {
            let ids = row.get("connectedUserIds").and_then(Value::as_array).into_iter().flatten();
            ids.filter_map(Value::as_str).map(str::to_owned).collect()
        };
        let (owner, old_owner) = (text(new, "userId"), text(old, "userId"));
        if kind == Kind::Delete {
            let fields = json!({ "userId": old_owner });
            log::info("[WATCHER STEAM] Deleting steam account for", fields);
            let mut affected = sharing(old);
            affected.insert(old_owner.to_owned());
            self.reset(affected).await;
            return;
        }
        let steam_id = new.get("steam32Id").and_then(Value::as_u64);
        let steam_id = steam_id.and_then(|id| u32::try_from(id).ok());
        let mmr = new.get("mmr").and_then(Value::as_f64);
        let (Some(steam_id), Some(mmr), false) = (steam_id, mmr, owner.is_empty()) else {
            return;
        };
        if kind == Kind::Update {
            let mut affected: BTreeSet<_> = &sharing(old) - &sharing(new);
            if owner != old_owner {
                affected.extend([owner.to_owned(), old_owner.to_owned()]);
            }
            self.reset(affected).await;
        }
        let rank = new.get("leaderboard_rank").and_then(Value::as_u64);
        let account = SteamAccount {
            steam_id,
            mmr,
            leaderboard_rank: rank.and_then(|rank| rank.try_into().ok()),
            has_name: !text(new, "name").is_empty(),
        };
        let is_playing = self.streamers.edit(owner, |streamer| {
            match streamer.accounts.iter_mut().find(|known| known.steam_id == steam_id) {
                Some(known) => *known = account,
                None => streamer.accounts.push(account),
            }
            let is_playing = streamer.steam_id == Some(steam_id);
            if is_playing {
                streamer.mmr = mmr;
            }
            is_playing
        });
        if is_playing == Some(true) && self.streamers.is_online(owner) {
            self.streamers.send_medal(owner);
        }
    }

    /// Has these users looked up again, because who owns a Steam account changed.
    async fn reset(&self, tokens: BTreeSet<String>) {
        for token in tokens.iter().filter(|token| !token.is_empty()) {
            let twitch_id = self.twitch_id(token);
            if twitch_id.is_some() {
                self.streamers.forget(token).await;
            }
            self.blocked.unblock(token);
            self.blocked.unblock(&twitch_id.unwrap_or_default());
        }
    }

    async fn gift_received(&self, gift: &Object) {
        let id = format!("eq.{}", text(gift, "subscriptionId"));
        let query = [("select", "userId"), ("id", id.as_str()), ("isGift", "eq.true")];
        let found = self.database.select("subscriptions", &query).await;
        let token = found.as_ref().ok().and_then(|rows| rows.first()?["userId"].as_str());
        let Some(token) = token else {
            let fields = json!({
                "error": found.as_ref().err().map(ToString::to_string),
                "giftId": gift.get("id"),
                "subscriptionId": gift.get("subscriptionId")
            });
            let message = "Error fetching subscription or subscription not found for gift";
            log::error(message, fields);
            return;
        };
        let locale = self.streamers.edit(token, |streamer| streamer.locale.clone());
        let Some(locale) = locale.filter(|_| self.streamers.is_online(token)) else {
            let message = "Gift notification skipped: Client not found or not online";
            log::info(message, json!({ "userId": token }));
            return;
        };
        let text = gift_text(&self.streamers.translations(), &locale, gift);
        log::info(&format!("Sending gift notification: {text}"), json!({}));
        self.streamers.say(token, &text);
    }
}

/// Thanks for a gift, with its length and message if there are any.
fn gift_text(i18n: &I18n, locale: &str, gift: &Object) -> String {
    let sender = text(gift, "senderName");
    let mut parts = vec![if sender.is_empty() {
        i18n.t(locale, "giftSubAnonymous", &Value::Null)
    } else {
        i18n.t(locale, "giftSub", &json!({ "senderName": sender }))
    }];
    let quantity = match gift.get("giftQuantity") {
        Some(Value::String(quantity)) => quantity.trim().parse().unwrap_or_default(),
        quantity => quantity.and_then(Value::as_f64).unwrap_or_default(),
    };
    if quantity > 0.0 {
        let count = |unit: &str| match quantity {
            1.0 => format!("(1 {unit})"),
            _ => format!("({quantity} {unit}s)"),
        };
        match text(gift, "giftType") {
            "monthly" => parts.push(count("month")),
            "annual" => parts.push(count("year")),
            "lifetime" => parts.push("(Lifetime)".to_owned()),
            "" => {
                let fields = json!({ "giftId": gift.get("id"), "giftQuantity": quantity });
                log::warn("Gift type missing, cannot determine duration string", fields);
            }
            _ => {}
        }
    } else if let Some(quantity) = gift.get("giftQuantity").filter(|value| !value.is_null()) {
        let fields = json!({ "giftId": gift.get("id"), "giftQuantity": quantity });
        log::warn("Gift quantity is invalid or not positive", fields);
    }
    let message = text(gift, "giftMessage").trim();
    if !message.is_empty() {
        parts.push(format!("\"{message}\""));
    }
    parts.join(" ")
}
