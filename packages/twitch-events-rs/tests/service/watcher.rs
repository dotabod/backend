//! Reacting to changes in the database.

use dotabod_common::realtime::{Change, Kind};
use serde_json::{json, Value};

use crate::fake::{start, Service, BOT, CRITICAL};

async fn change(service: &Service, kind: Kind, table: &str, new: Value, old: Value) {
    let row = |value: Value| value.as_object().cloned().unwrap_or_default();
    let change = Change { kind, table: table.to_owned(), new: row(new), old: row(old) };
    service.events.handle_change(change).await;
}

fn account(provider: &str, requires_refresh: bool) -> Value {
    json!({
        "provider": provider, "providerAccountId": "1",
        "requires_refresh": requires_refresh, "userId": "user-1"
    })
}

async fn sign_in_again(service: &Service) {
    let (new, old) = (account("twitch", false), account("twitch", true));
    change(service, Kind::Update, "accounts", new, old).await;
}

#[tokio::test]
async fn sets_up_new_and_returning_streamers() {
    let service = start(&["1"]).await;
    change(&service, Kind::Insert, "accounts", account("twitch", false), Value::Null).await;
    assert_eq!(service.world().creates.len(), 11);
    assert_eq!(service.world().written("users").len(), 1);

    let service = start(&["1"]).await;
    sign_in_again(&service).await;
    assert_eq!(service.world().creates.len(), 11);
}

#[tokio::test]
async fn ignores_changes_that_do_not_matter() {
    let service = start(&["1"]).await;
    let user = json!({ "displayName": "Same", "id": "user-1", "name": "same" });
    let (yes, no) = (true, false);
    let new = |provider| account(provider, no);
    change(&service, Kind::Insert, "accounts", new("discord"), Value::Null).await;
    change(&service, Kind::Update, "accounts", new("discord"), account("discord", yes)).await;
    change(&service, Kind::Update, "accounts", new("twitch"), account("twitch", no)).await;
    change(&service, Kind::Update, "accounts", account("twitch", yes), new("twitch")).await;
    change(&service, Kind::Delete, "accounts", Value::Null, new("discord")).await;
    change(&service, Kind::Update, "users", user.clone(), user).await;
    let world = service.world();
    assert!(world.creates.is_empty() && world.deletes.is_empty() && world.writes.is_empty());
}

#[tokio::test]
async fn turns_the_bot_on_again_only_if_the_lost_access_turned_it_off() {
    for (reason, is_lifted) in [("TOKEN_REVOKED", true), ("MANUAL_DISABLE", false)] {
        let service = start(&["1"]).await;
        service.world().turn_off("1", reason);
        sign_in_again(&service).await;
        let world = service.world();
        assert_eq!(world.written("settings").len(), usize::from(is_lifted));
        assert_eq!(world.written("disable_notifications").len(), usize::from(is_lifted));
        if is_lifted {
            assert_eq!(world.written("settings")[0]["value"], false);
            assert_eq!(world.written("disable_notifications")[0]["auto_resolved"], true);
        }
    }

    let service = start(&["1"]).await;
    service.world().turn_off("1", "TOKEN_REVOKED");
    service.world().refused.insert("stream.online", (500, ""));
    sign_in_again(&service).await;
    assert!(service.world().written("settings").is_empty());
}

#[tokio::test]
async fn notices_that_the_bot_signed_in_again() {
    let service = start(&[]).await;
    service.events.twitch().bot_is_banned().await;
    service.events.twitch().set_bot_banned(true);
    let row = |flag: bool| json!({ "provider": "twitch", "providerAccountId": BOT, "requires_refresh": flag });
    change(&service, Kind::Update, "accounts", row(false), row(true)).await;
    assert!(!service.events.twitch().bot_is_banned().await);
}

#[tokio::test]
async fn deletes_the_subscriptions_of_deleted_and_banned_users() {
    let is_banned = |at: Value| json!({ "banned_at": at, "id": "user-1" });
    for (kind, table, new, old) in [
        (Kind::Delete, "accounts", Value::Null, account("twitch", false)),
        (Kind::Update, "users", is_banned(json!("2026-05-24")), is_banned(Value::Null)),
    ] {
        let service = start(&["1", "2"]).await;
        service.world().add_subscriptions("1", &CRITICAL);
        service.world().add_subscriptions("2", &CRITICAL);
        service.events.check_subscriptions().await.unwrap();
        change(&service, kind, table, new, old).await;
        {
            let world = service.world();
            assert_eq!(world.deletes.len(), 4);
            assert!(world.deletes.iter().all(|id| id.starts_with("1-")));
            assert!(world.writes.is_empty());
        }
        // They are gone from memory too.
        service.events.check_subscriptions().await.unwrap();
        assert_eq!(service.world().creates.len(), 4);
    }
}

#[tokio::test]
async fn fetches_the_new_name_without_subscribing() {
    for old_name in [json!("TECHLEED"), Value::Null] {
        let service = start(&["1"]).await;
        let new = json!({ "displayName": "JAMESLEED", "id": "user-1", "name": "techleed" });
        let old = json!({ "displayName": old_name, "id": "user-1", "name": "techleed" });
        change(&service, Kind::Update, "users", new, old).await;
        let world = service.world();
        assert_eq!(world.written("users"), [&json!({ "displayName": "Cool", "name": "cool" })]);
        assert!(world.creates.is_empty());
    }
}
