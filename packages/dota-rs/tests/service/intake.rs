//! Which packets are accepted, whose account they belong to, and what the overlay is told.

use std::time::Duration;

use dotabod_dota::accounts::Who;
use dotabod_dota::http::Reply;
use serde_json::{json, Value};

use crate::stage::{Stage, POST_GAME, STEAM_ID, TOKEN};

const FIRST_STEAM_ID: u64 = 76_561_197_960_265_728;

fn steam_id(account: u32) -> Value {
    json!({ "player": { "steamid": (FIRST_STEAM_ID + u64::from(account)).to_string() } })
}

async fn receive(stage: &Stage, token: Value) -> Reply {
    let mut packet = stage.packet("1", json!({}));
    packet["auth"]["token"] = token;
    stage.app.receive(packet.as_object().unwrap().clone()).await
}

#[tokio::test]
async fn answers_packets_that_it_does_not_use() {
    let stage = Stage::with(json!({ "stream_online": false })).await;
    stage.app.blocked.block("banned");
    for (token, text, hold) in [
        (json!("banned"), "Invalid token, skipping auth check", true),
        (json!("unknown"), "Invalid token, skipping auth check", true),
        (json!(""), "Invalid token, skipping auth check", true),
        (json!(null), "Invalid token, skipping auth check", true),
        (json!(0), "Invalid token, skipping auth check", true),
        (json!(123), "Invalid request! No token provided.", false),
        (json!(TOKEN), "Stream offline", true),
    ] {
        let reply = receive(&stage, token.clone()).await;
        assert_eq!((reply.body.contains(text), reply.hold), (true, hold), "{token}");
    }
    assert_eq!(stage.app.health.total_posts(), 7);
    // Kept, so that everything works as soon as the stream starts.
    let has_packet = stage.channel().update(|state| state.session.has_pending());
    assert!(has_packet && stage.channel().view().packet.is_none());
    stage.app.blocked.block(TOKEN);
    assert!(receive(&stage, json!(TOKEN)).await.body.contains("Invalid token"));
}

#[tokio::test]
async fn looks_a_new_streamer_up_once() {
    let stage = Stage::new().await;
    stage.app.forget(&stage.channel()).await;
    let (first, second) =
        tokio::join!(receive(&stage, json!(TOKEN)), receive(&stage, json!(TOKEN)));
    assert!(first.body.contains("ok"));
    assert!(second.body.contains("Still validating token") && !second.hold);
}

#[tokio::test]
async fn follows_the_streamer_to_another_linked_account() {
    let accounts = json!([
        { "leaderboard_rank": null, "mmr": 3000, "name": "Main", "steam32Id": STEAM_ID },
        { "leaderboard_rank": null, "mmr": 2000, "name": "Smurf", "steam32Id": 888 }
    ]);
    let stage = Stage::with(json!({ "SteamAccount": accounts })).await;
    stage.send("1", json!({})).await;
    stage.overlay("update-medal");
    stage.send("1", json!({})).await;
    assert!(stage.overlay("update-medal").is_empty(), "nothing changed");
    stage.win("1", "radiant").await;
    stage.send("2", steam_id(888)).await;
    let streamer = stage.channel().view().streamer;
    assert_eq!((streamer.steam_id, streamer.mmr), (Some(888), 2000.0));
    assert_eq!(stage.overlay("update-medal")[0]["mmr"], 2000.0);
    // Both accounts are the streamer's, so nobody is sharing.
    assert!(stage.tables.lock().unwrap().all("disable_notifications").is_empty());
}

#[tokio::test]
async fn follows_one_of_two_games_until_it_ends() {
    let accounts = json!([
        { "leaderboard_rank": null, "mmr": 3000, "name": "Main", "steam32Id": STEAM_ID },
        { "leaderboard_rank": null, "mmr": 2000, "name": "Smurf", "steam32Id": 888 }
    ]);
    let stage = Stage::with(json!({ "SteamAccount": accounts })).await;
    stage.play("101", json!({})).await;
    for _ in 0..3 {
        stage.send("102", steam_id(888)).await;
        stage.send("101", json!({})).await;
    }
    stage.send("102", steam_id(888)).await;
    let view = stage.channel().view();
    assert_eq!((view.match_id(), view.streamer.steam_id), (Some("101"), Some(STEAM_ID)));
    assert_eq!(stage.redis.get("a:matchId").as_deref(), Some("101"));

    stage.win("101", "radiant").await;
    stage.send("102", steam_id(888)).await;
    let view = stage.channel().view();
    assert_eq!((view.match_id(), view.streamer.steam_id), (Some("102"), Some(888)));
    stage.run_delayed().await;
    assert_eq!(stage.row("101")["won"], json!(true));
    let calls = stage.twitch_calls();
    assert_eq!(calls.iter().filter(|call| *call == "end prediction-1 won").count(), 1);
}

#[tokio::test]
async fn links_a_new_account() {
    let user = json!({ "SteamAccount": [], "mmr": 4000 });
    let stage = Stage::with(user).await;
    stage.send("1", steam_id(999)).await;
    let accounts = stage.tables.lock().unwrap().all("steam_accounts");
    let expected = json!({ "mmr": 4000, "name": "Anna", "steam32Id": 999, "userId": TOKEN });
    assert_eq!(accounts.last(), Some(&expected));
    let user = stage.tables.lock().unwrap().row("users", TOKEN);
    assert_eq!((&user["mmr"], &user["steam32Id"]), (&json!(0), &Value::Null));
    let streamer = stage.channel().view().streamer;
    assert_eq!((streamer.steam_id, streamer.mmr, streamer.accounts.len()), (Some(999), 4000.0, 1));
}

#[tokio::test]
async fn an_account_of_someone_else_stops_the_bot_until_it_is_free() {
    let stage = Stage::new().await;
    let other = json!({
        "connectedUserIds": ["c"], "id": "s2", "mmr": 5000, "steam32Id": 999, "userId": "b"
    });
    stage.tables.lock().unwrap().insert("steam_accounts", [other]);
    stage.send("1", steam_id(999)).await;
    assert!(stage.channel().view().multi_account);
    stage.play("1", steam_id(999)).await;
    assert!(stage.twitch_calls().is_empty());
    let connected = stage.tables.lock().unwrap().row("steam_accounts", "s2");
    assert_eq!(connected["connectedUserIds"], json!(["c", TOKEN]));
    assert_eq!(stage.channel().view().streamer.steam_id, Some(STEAM_ID));

    // The other user gave it up, which is only noticed after a while.
    let set_owner = |tables: &mut crate::database::Tables| {
        tables.writes.clear();
        tables.change("steam_accounts", "s2", "userId", json!(TOKEN));
    };
    set_owner(&mut stage.tables.lock().unwrap());
    stage.send("1", steam_id(999)).await;
    assert!(stage.channel().view().multi_account);
    stage.pass(Duration::from_secs(30)).await;
    // One packet both frees the streamer and is acted on.
    stage.send("1", steam_id(999)).await;
    let view = stage.channel().view();
    assert!(!view.multi_account);
    assert_eq!((view.streamer.steam_id, view.streamer.mmr), (Some(999), 5000.0));
}

#[tokio::test]
async fn a_failed_lookup_blocks_nobody_new() {
    let stage = Stage::new().await;
    stage.send("1", json!({})).await;
    stage.tables.lock().unwrap().failures.push((503, ""));
    let packet = json!({ "map": { "matchid": "0" }, "player": { "activity": "menu",
        "steamid": (FIRST_STEAM_ID + 999).to_string() } });
    stage.send("0", packet).await;
    assert!(!stage.channel().view().multi_account);
}

#[tokio::test]
async fn warns_once_when_two_people_use_one_setup() {
    let stage = Stage::new().await;
    let list = r#"["555"]"#.to_owned();
    stage.redis.data.lock().unwrap().insert("token:a:activeSteam32Ids".to_owned(), list);
    stage.play("1", json!({})).await;
    stage.play("1", json!({})).await;
    let told = stage.tables.lock().unwrap().all("disable_notifications");
    assert_eq!(told.len(), 1);
    assert_eq!(
        (&told[0]["reason"], &told[0]["user_id"]),
        (&json!("ACCOUNT_SHARING"), &json!(TOKEN))
    );
    let metadata = &told[0]["metadata"];
    assert_eq!(metadata["all_active_steam_ids"], json!(["555", "777"]));
    assert_eq!(metadata["primary_steam32_id"], "555");
    // Never turned off: the streamer may have done that on purpose.
    assert!(stage
        .tables
        .lock()
        .unwrap()
        .all("settings")
        .iter()
        .all(|row| { row["key"] != "commandDisable" }));
    let warnings = stage.chat().into_iter().filter(|line| line.contains("is blocked"));
    assert_eq!(warnings.count(), 1);
}

#[tokio::test]
async fn tells_the_overlay_what_to_hide() {
    let stage = Stage::new().await;
    let state =
        |name: &str| json!({ "map": { "game_state": format!("DOTA_GAMERULES_STATE_{name}") } });
    let pick = json!({
        "hero": { "id": 5, "name": "" },
        "map": { "game_state": "DOTA_GAMERULES_STATE_HERO_SELECTION" }
    });
    stage.send("1", pick).await;
    stage.send("1", state("STRATEGY_TIME")).await;
    stage.send("1", state("GAME_IN_PROGRESS")).await;
    stage.send("1", state("GAME_IN_PROGRESS")).await;
    let blocks = stage.overlay("block");
    let kinds: Vec<_> = blocks.iter().map(|block| block["type"].clone()).collect();
    assert_eq!(kinds, ["strategy", "empty", "playing"]);
    let expected = json!({
        "matchId": "1", "state": "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS", "team": "radiant",
        "type": "playing"
    });
    assert_eq!(blocks[2], expected);

    // An overlay that opens during the match gets the same.
    stage.app.overlay_connected(TOKEN).await;
    stage.settle().await;
    assert_eq!(stage.overlay("block"), [expected]);
}

#[tokio::test]
async fn shows_nothing_once_dota_stops_sending() {
    let stage = Stage::new().await;
    stage.send("1", json!({})).await;
    stage.app.expire_packets();
    stage.settle().await;
    assert_eq!(stage.overlay("block").len(), 1);
    // In two steps, so that the overlay can answer a ping in between.
    stage.pass(Duration::from_secs(38)).await;
    stage.pass(Duration::from_secs(38)).await;
    stage.app.expire_packets();
    stage.app.expire_packets();
    stage.settle().await;
    let stale = json!({ "matchId": null, "state": "GSI_STALE", "team": null, "type": null });
    assert_eq!(stage.overlay("block"), [stale]);
    assert_eq!(stage.overlay("notable-players"), [json!([])]);
}

#[tokio::test]
async fn a_bot_that_is_turned_off_does_nothing() {
    let stage = Stage::new().await;
    stage.channel().update(|state| state.disabled = true);
    stage.play("1", json!({})).await;
    stage.win("1", "radiant").await;
    assert!(stage.twitch_calls().is_empty() && stage.chat().is_empty());
    assert!(stage.overlay("block").is_empty());
}

#[tokio::test]
async fn a_match_costs_few_redis_commands_per_packet() {
    let stage = Stage::new().await;
    stage.play("1", json!({})).await;
    let count = || stage.redis.commands.load(std::sync::atomic::Ordering::Relaxed);
    let before = count();
    for _ in 0..20 {
        stage.send("1", json!({})).await;
    }
    // Reads the match ID and the accounts in use together.
    assert_eq!(count() - before, 20);
}

#[tokio::test]
async fn sends_timers_to_an_overlay_that_was_opened_again() {
    let stage = Stage::new().await;
    stage.send("1", json!({})).await;
    let event = json!([{ "event_type": "roshan_killed", "game_time": 150 }]);
    stage.send("1", json!({ "events": event })).await;
    assert_eq!(stage.overlay("roshan-killed").len(), 1);
    stage.app.overlay_connected(TOKEN).await;
    stage.settle().await;
    let roshan = stage.overlay("roshan-killed");
    assert_eq!((roshan.len(), &roshan[0]["count"]), (1, &json!(1)));
}

#[tokio::test]
async fn finds_streamers_by_name() {
    let stage = Stage::new().await;
    assert!(stage.app.channels.by_name("#Anna").is_some());
    let map = json!({ "map": { "game_state": POST_GAME } });
    stage.send("1", map).await;
    assert!(stage.app.find(Who::TwitchId("7")).await.is_some());
}
