use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dotabod_common::i18n::I18n;
use dotabod_common::realtime::{Change, Kind};
use dotabod_dota::blocked_tokens::BlockedTokens;
use dotabod_dota::settings::Subscription;
use dotabod_dota::setup_signals;
use dotabod_dota::streamer::{SteamAccount, Streamer};
use dotabod_dota::watcher::{Profile, Streamers, Watcher};
use serde_json::{json, Value};

use crate::database::{self, Shared};
use crate::redis::FakeRedis;

/// Keeps the streamers and writes down everything else.
#[derive(Default)]
struct Fake {
    loaded: Mutex<HashMap<String, (Streamer, bool)>>,
    done: Mutex<Vec<String>>,
}

impl Fake {
    fn add(&self, line: String) {
        self.done.lock().unwrap().push(line);
    }
}

impl Streamers for Fake {
    fn edit<T>(&self, token: &str, edit: impl FnOnce(&mut Streamer) -> T) -> Option<T> {
        self.loaded.lock().unwrap().get_mut(token).map(|(streamer, _)| edit(streamer))
    }

    fn is_online(&self, token: &str) -> bool {
        self.loaded.lock().unwrap().get(token).is_some_and(|(_, online)| *online)
    }

    fn set_online(&self, token: &str, online: bool) {
        self.loaded.lock().unwrap().get_mut(token).unwrap().1 = online;
    }

    fn set_profile(&self, token: &str, profile: Profile<'_>) {
        let started = profile.stream_started.map(|at| at.to_string());
        self.add(format!("profile {token} {} {started:?}", profile.name));
    }

    fn set_scope(&self, token: &str, scope: &str) {
        self.add(format!("scope {token} {scope}"));
    }

    async fn forget(&self, token: &str) {
        self.loaded.lock().unwrap().remove(token);
        self.add(format!("forget {token}"));
    }

    async fn reload_tokens(&self, twitch_id: &str) {
        self.add(format!("tokens {twitch_id}"));
    }

    async fn toggle(&self, token: &str, disabled: bool) {
        self.add(format!("toggle {token} {disabled}"));
    }

    fn clear_disabled(&self, token: &str) {
        self.add(format!("clear {token}"));
    }

    fn send_record(&self, token: &str, adjusted: bool) {
        self.add(format!("record {token} {adjusted}"));
    }

    fn send_medal(&self, token: &str) {
        self.add(format!("medal {token}"));
    }

    fn send_refresh(&self, token: &str, what: &str) {
        self.add(format!("refresh {token} {what}"));
    }

    fn say(&self, token: &str, text: &str) {
        self.add(format!("say {token} {text}"));
    }

    fn translations(&self) -> Arc<I18n> {
        let english = json!({ "en": {
            "giftSub": "{{senderName}} gifted Pro", "giftSubAnonymous": "Someone gifted Pro"
        } });
        Arc::new(I18n::new(english.as_object().unwrap()))
    }
}

struct Bench {
    watcher: Watcher<Fake>,
    tables: Shared,
    _redis: Arc<FakeRedis>,
}

impl Bench {
    /// Loads each user with the Twitch ID `tw-<token>`, Steam account 777 and 5000 MMR.
    async fn new(tokens: &[&str], online: bool) -> Self {
        let (redis, store) = FakeRedis::start().await;
        let (tables, database) = database::start().await;
        let streamers = Fake::default();
        for token in tokens {
            let streamer = Streamer {
                token: (*token).to_owned(),
                twitch_id: format!("tw-{token}"),
                locale: "en".to_owned(),
                mmr: 5000.0,
                steam_id: Some(777),
                accounts: vec![SteamAccount {
                    steam_id: 777,
                    mmr: 5000.0,
                    leaderboard_rank: None,
                    has_name: true,
                }],
                ..Streamer::default()
            };
            streamers.loaded.lock().unwrap().insert((*token).to_owned(), (streamer, online));
        }
        let blocked = Arc::new(BlockedTokens::new(store));
        let watcher = Watcher { streamers: Arc::new(streamers), database, blocked };
        Self { watcher, tables, _redis: redis }
    }

    /// Returns what happened.
    async fn fire(&self, kind: Kind, table: &str, new: Value, old: Value) -> Vec<String> {
        let row = |value: Value| value.as_object().cloned().unwrap_or_default();
        let change = Change { kind, table: table.to_owned(), new: row(new), old: row(old) };
        self.watcher.apply(change).await;
        std::mem::take(&mut self.watcher.streamers.done.lock().unwrap())
    }

    fn blocked(&self, ids: &[&str]) -> Vec<bool> {
        ids.iter().map(|id| self.watcher.blocked.contains(id)).collect()
    }

    fn streamer(&self, token: &str) -> Streamer {
        self.watcher.streamers.edit(token, |streamer| streamer.clone()).unwrap()
    }
}

const BANNED: &str = "2026-05-24T00:00:00.000Z";

#[tokio::test]
async fn a_ban_drops_the_streamer_and_blocks_both_ids() {
    let bench = Bench::new(&["a"], true).await;
    let ban = |id: &str| (json!({ "banned_at": BANNED, "id": id }), json!({ "banned_at": null }));
    let (new, old) = ban("a");
    assert_eq!(bench.fire(Kind::Update, "users", new.clone(), old.clone()).await, ["forget a"]);
    // The database may repeat a change.
    assert!(bench.fire(Kind::Update, "users", new, old).await.is_empty());
    assert_eq!(bench.blocked(&["a", "tw-a"]), [true, true]);
    let (new, old) = ban("not-loaded");
    assert!(bench.fire(Kind::Update, "users", new, old).await.is_empty());
    assert_eq!(bench.blocked(&["not-loaded"]), [true]);
}

#[tokio::test]
async fn an_unban_or_a_deletion_lets_the_user_back_in() {
    let bench = Bench::new(&["a", "b"], true).await;
    for id in ["a", "tw-a", "b", "tw-b", "cold"] {
        bench.watcher.blocked.block(id);
    }
    for id in ["a", "cold"] {
        let new = json!({ "banned_at": null, "id": id });
        bench.fire(Kind::Update, "users", new, json!({ "banned_at": BANNED })).await;
    }
    let deleted = bench.fire(Kind::Delete, "users", Value::Null, json!({ "id": "b" })).await;
    assert_eq!(deleted, ["forget b"]);
    assert_eq!(bench.blocked(&["a", "tw-a", "b", "tw-b", "cold"]), [false; 5]);
}

fn user(online: bool, started: Value, mmr: u32) -> Value {
    json!({
        "banned_at": null, "beta_tester": false, "id": "a", "locale": "en", "mmr": mmr,
        "name": "Anna", "stream_online": online, "stream_start_date": started
    })
}

#[tokio::test]
async fn follows_the_stream_going_online_and_offline() {
    let bench = Bench::new(&["a"], false).await;
    bench.tables.lock().unwrap().insert(
        "ScheduledMessage",
        [json!({
            "id": "m", "isForAllUsers": false, "message": "Hi {username}",
            "sendAt": "2026-01-01T00:00:00.000Z", "status": "PENDING", "userId": "a"
        })],
    );
    let live = user(true, json!("2026-09-04T12:00:00"), 5000);
    let offline = user(false, Value::Null, 5000);
    let online = bench.fire(Kind::Update, "users", live.clone(), offline.clone()).await;
    let profile = r#"profile a Anna Some("2026-09-04T12:00:00Z")"#;
    assert_eq!(online, [profile, "refresh a mutate", "say a Hi Anna", "record a false"]);
    assert!(bench.watcher.streamers.is_online("a"));
    let ended = bench.fire(Kind::Update, "users", offline, live).await;
    assert_eq!(ended, ["profile a Anna None", "refresh a mutate"]);
    assert!(!bench.watcher.streamers.is_online("a"));
    assert_eq!(bench.blocked(&["a", "tw-a"]), [false, false]);
}

#[tokio::test]
async fn sends_a_changed_rating_but_never_zero() {
    let bench = Bench::new(&["a"], true).await;
    let row = |mmr| user(true, Value::Null, mmr);
    let changed = bench.fire(Kind::Update, "users", row(5100), row(5000)).await;
    assert_eq!(changed[1..], ["medal a"]);
    let zero = bench.fire(Kind::Update, "users", row(0), row(5100)).await;
    assert_eq!(zero.len(), 1);
    assert_eq!(bench.streamer("a").mmr, 5100.0);
}

#[tokio::test]
async fn follows_twitch_sign_ins() {
    let account = |refresh: bool, access: &str| {
        json!({
            "access_token": access, "providerAccountId": "tw-a", "requires_refresh": refresh,
            "scope": "s", "userId": "a"
        })
    };
    let bench = Bench::new(&["a"], true).await;
    let same = bench.fire(Kind::Update, "accounts", account(false, "x"), account(false, "x")).await;
    assert!(same.is_empty());
    let renewed =
        bench.fire(Kind::Update, "accounts", account(false, "y"), account(false, "x")).await;
    assert_eq!(renewed, ["scope a s", "tokens tw-a"]);
    let ended = bench.fire(Kind::Update, "accounts", account(true, "y"), account(false, "y")).await;
    assert_eq!(ended, ["forget a"]);
    assert_eq!(bench.blocked(&["a", "tw-a"]), [true, true]);
    bench.fire(Kind::Update, "accounts", account(false, "z"), account(true, "y")).await;
    assert_eq!(bench.blocked(&["a", "tw-a"]), [false, false]);

    let bench = Bench::new(&["a"], true).await;
    let back = bench.fire(Kind::Update, "accounts", account(false, "z"), account(true, "y")).await;
    assert_eq!(back, ["scope a s", "tokens tw-a", "forget a"]);
}

#[tokio::test]
async fn applies_settings_but_not_setup_signals() {
    let bench = Bench::new(&["a"], false).await;
    let set = |user: &str, key: &str, value: Value| {
        let row = json!({ "key": key, "userId": user, "value": value });
        bench.fire(Kind::Update, "settings", row, Value::Null)
    };
    for key in setup_signals::KEYS {
        assert!(set("a", key, json!(true)).await.is_empty(), "{key}");
    }
    let days = set("a", "wlStatsDays", json!(30)).await;
    assert_eq!(days, ["record a false", "refresh a wlStatsDays"]);
    assert_eq!(bench.streamer("a").settings.raw("wlStatsDays"), json!(30));
    let on = set("a", "commandDisable", json!(false)).await;
    assert_eq!(on, ["clear a", "toggle a false", "refresh a commandDisable"]);
    let not_loaded = set("b", "commandDisable", json!(true)).await;
    assert_eq!(not_loaded, ["toggle b true"]);
    for (value, disabled) in [(json!("true"), true), (json!(1), true), (Value::Null, false)] {
        assert_eq!(set("b", "commandDisable", value).await, [format!("toggle b {disabled}")]);
    }
    let row = json!({ "user_id": "a" });
    let corrected = bench.fire(Kind::Insert, "win_loss_adjustments", row, Value::Null).await;
    assert_eq!(corrected, ["record a true"]);
}

fn steam(owner: &str, sharing: &[&str], mmr: u32) -> Value {
    json!({
        "connectedUserIds": sharing, "leaderboard_rank": 123, "mmr": mmr, "name": "x",
        "steam32Id": 777, "userId": owner
    })
}

#[tokio::test]
async fn looks_users_up_again_when_a_steam_account_changes_hands() {
    for (kind, new, old, expected) in [
        (Kind::Delete, Value::Null, steam("gone", &["b"], 1), vec!["forget b"]),
        (Kind::Delete, Value::Null, steam("a", &["b"], 1), vec!["forget a", "forget b"]),
        (Kind::Update, steam("b", &[], 1), steam("a", &["b"], 1), vec!["forget a", "forget b"]),
        (Kind::Update, steam("a", &["c"], 5000), steam("a", &["b", "c"], 5000), vec!["forget b"]),
    ] {
        let bench = Bench::new(&["a", "b", "c"], false).await;
        bench.watcher.blocked.block("b");
        bench.watcher.blocked.block("tw-b");
        assert_eq!(bench.fire(kind, "steam_accounts", new, old).await, expected);
        assert_eq!(bench.blocked(&["b", "tw-b"]), [false, false]);
    }
}

#[tokio::test]
async fn updates_a_steam_account_in_place() {
    let bench = Bench::new(&["a", "b"], true).await;
    let (new, old) = (steam("a", &["b"], 5100), steam("a", &["b"], 5000));
    assert_eq!(bench.fire(Kind::Update, "steam_accounts", new, old).await, ["medal a"]);
    let streamer = bench.streamer("a");
    assert_eq!((streamer.mmr, streamer.accounts.len()), (5100.0, 1));
    assert_eq!(streamer.accounts[0].leaderboard_rank, Some(123));
}

#[tokio::test]
async fn keeps_the_subscription_that_is_active() {
    let bench = Bench::new(&["a"], true).await;
    let row = |id: &str, status: &str| json!({ "id": id, "isGift": false, "status": status, "tier": "PRO", "userId": "a" });
    let current = || bench.streamer("a").subscription.map(|Subscription { id, .. }| id);
    bench.fire(Kind::Insert, "subscriptions", row("one", "CANCELED"), Value::Null).await;
    assert_eq!(current(), None);
    bench.fire(Kind::Insert, "subscriptions", row("one", "ACTIVE"), Value::Null).await;
    bench.fire(Kind::Update, "subscriptions", row("other", "CANCELED"), Value::Null).await;
    assert_eq!(current().as_deref(), Some("one"));
    bench.tables.lock().unwrap().insert("subscriptions", [row("two", "TRIALING")]);
    bench.fire(Kind::Update, "subscriptions", row("one", "CANCELED"), Value::Null).await;
    assert_eq!(current().as_deref(), Some("two"));
    bench.fire(Kind::Delete, "subscriptions", Value::Null, row("two", "TRIALING")).await;
    assert_eq!(current(), None);
}

#[tokio::test]
async fn thanks_for_gifts_while_live() {
    let gift = |changes: Value| {
        let mut row = json!({ "id": "g", "subscriptionId": "s" });
        row.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        row
    };
    let full = json!({
        "giftMessage": " gl ", "giftQuantity": 3, "giftType": "monthly", "senderName": "Ben"
    });
    for (online, changes, expected) in [
        (true, full.clone(), vec![r#"say a Ben gifted Pro (3 months) "gl""#]),
        (true, json!({}), vec!["say a Someone gifted Pro"]),
        (
            true,
            json!({ "giftQuantity": 1, "giftType": "annual" }),
            vec!["say a Someone gifted Pro (1 year)"],
        ),
        (
            true,
            json!({ "giftQuantity": 1, "giftType": "lifetime" }),
            vec!["say a Someone gifted Pro (Lifetime)"],
        ),
        (false, full, vec![]),
    ] {
        let bench = Bench::new(&["a"], online).await;
        let row = json!({ "id": "s", "isGift": true, "userId": "a" });
        bench.tables.lock().unwrap().insert("subscriptions", [row]);
        let said = bench.fire(Kind::Insert, "gift_subscriptions", gift(changes), Value::Null).await;
        assert_eq!(said, expected);
    }
}
