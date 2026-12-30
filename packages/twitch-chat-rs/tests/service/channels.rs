//! Events about streamers and their permissions.

use std::time::Duration;

use serde_json::{json, Value};
use tokio::time::sleep;

use crate::fake::{start, BOT, SPEED};

/// How long the end of a stream is held back.
const OFFLINE_AFTER: Duration = Duration::from_millis(10_000 / SPEED as u64);

fn channel(id: &str) -> Value {
    json!({
        "broadcaster_user_id": id,
        "broadcaster_user_login": "streamer",
        "broadcaster_user_name": "Streamer",
        "id": "9001",
        "started_at": "2026-05-20T00:00:00Z",
        "type": "live"
    })
}

#[tokio::test]
async fn stores_when_a_stream_starts_and_ends() {
    let mut service = start().await;
    let mut twitch = service.session().await;
    // The first stream was only interrupted.
    twitch.event("stream.offline", json!({}), channel("1")).await;
    sleep(OFFLINE_AFTER / 5).await;
    twitch.event("stream.online", json!({}), channel("stranger")).await;
    twitch.event("stream.online", json!({}), channel("1")).await;
    twitch.event("stream.offline", json!({}), channel("2")).await;
    sleep(OFFLINE_AFTER / 2).await;
    assert_eq!(service.world().writes.len(), 1);
    service.until(|world| world.writes.len() == 2).await;
    assert_eq!(service.world().writes[1].0, "PATCH users eq.user-2");
    twitch.event("stream.offline", json!({}), channel("1")).await;
    service.until(|world| world.writes.len() == 3).await;

    let world = service.world();
    let start = world.written("PATCH users eq.user-1")[0];
    assert_eq!(start["stream_online"], true);
    assert_eq!(start["stream_start_date"], "2026-05-20T00:00:00Z");
    assert!(start["updated_at"].is_string());
    let end = world.written("PATCH users eq.user-1")[1];
    assert_eq!(end["stream_online"], false);
    assert_eq!(end.get("stream_start_date"), None);
    assert_eq!(world.written("PATCH users eq.user-2")[0]["stream_online"], false);
}

#[tokio::test]
async fn stores_a_new_name_but_nothing_empty() {
    let mut service = start().await;
    let mut twitch = service.session().await;
    let user = json!({
        "description": "", "email": "", "user_id": "1", "user_login": "new", "user_name": "Нью"
    });
    twitch.event("user.update", json!({ "user_id": "1" }), user).await;
    let user = json!({ "email": "a@b.c", "user_id": "2", "user_login": "two", "user_name": "Two" });
    twitch.event("user.update", json!({ "user_id": "2" }), user).await;
    service.until(|world| world.writes.len() == 2).await;
    let world = service.world();
    let changes = json!({ "name": "new", "displayName": "Нью" });
    assert_eq!(world.written("PATCH users eq.user-1"), [&changes]);
    let changes = json!({ "name": "two", "displayName": "Two", "email": "a@b.c" });
    assert_eq!(world.written("PATCH users eq.user-2"), [&changes]);
}

fn revocation(kind: &str, condition: Value) -> Value {
    json!({ "subscription": { "condition": condition, "status": "authorization_revoked", "type": kind } })
}

#[tokio::test]
async fn reports_each_user_once_in_a_burst_of_revocations() {
    let mut service = start().await;
    let mut twitch = service.session().await;
    for kind in ["stream.online", "stream.offline", "channel.poll.end"] {
        for id in ["1", "2"] {
            let condition = json!({ "broadcaster_user_id": id });
            twitch.send("revocation", revocation(kind, condition)).await;
        }
    }
    twitch.send("revocation", revocation("user.update", json!({ "user_id": "3" }))).await;
    twitch.send("revocation", revocation("drop.entitlement.grant", json!({}))).await;
    let user = json!({ "client_id": "client", "user_id": "4", "user_login": null });
    twitch.event("user.authorization.revoke", json!({}), user).await;
    service.until(|world| world.told.last().is_some_and(|(_, id)| id == "4")).await;
    let expected = ["1", "2", "3", "4"].map(|id| ("revoke", id.to_owned()));
    assert_eq!(service.world().told, expected);
    assert!(!service.chat.twitch().bot_is_banned().await);
}

#[tokio::test]
async fn notices_that_twitch_banned_the_bot() {
    let mut service = start().await;
    let mut twitch = service.session().await;
    assert!(!service.chat.twitch().bot_is_banned().await);
    // Twitch ends the subscription to every chat, but the streamers did nothing.
    let condition = json!({ "broadcaster_user_id": "1", "user_id": BOT });
    twitch.send("revocation", revocation("channel.chat.message", condition)).await;
    let user = json!({ "client_id": "client", "user_id": "5", "user_login": "five" });
    twitch.event("user.authorization.grant", json!({}), user.clone()).await;
    service.until(|world| world.told == [("grant", "5".to_owned())]).await;
    assert!(service.chat.twitch().bot_is_banned().await);

    service.chat.twitch().set_bot_banned(false);
    let condition = json!({ "broadcaster_user_id": BOT, "user_id": BOT });
    twitch.send("revocation", revocation("channel.chat.message", condition)).await;
    service.until(|world| world.told.len() == 2).await;
    assert_eq!(service.world().told[1], ("revoke", BOT.to_owned()));
    assert!(service.chat.twitch().bot_is_banned().await);
}
