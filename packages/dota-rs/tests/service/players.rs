//! Who plays in a match, from stored games, Steam and clips.

use dotabod_dota::channel::View;
use dotabod_dota::roster::Source;
use serde_json::{json, Value};

use crate::stage::{Stage, STEAM_ID, TOKEN};

async fn view(stage: &Stage) -> View {
    stage.send("7", json!({})).await;
    stage.channel().view()
}

fn store_game(stage: &Stage) {
    let players = json!([
        { "accountid": 11, "heroid": 1, "player_name": "Misread" }, { "accountid": 12, "heroid": 2 }
    ]);
    let game = json!({ "match": { "game_mode": 22, "match_id": "7" }, "players": players });
    let known = json!({ "account_id": 11, "channel": null, "country_code": "UA", "name": "Pro" });
    let hidden = json!({ "account_id": 12, "channel": "other", "country_code": "", "name": "No" });
    stage.mongo.lock().unwrap().collections.extend([
        ("delayedGames", vec![game]),
        ("gameModes", vec![json!({ "id": 22, "name": "All Pick" })]),
        ("notablePlayers", vec![known, hidden]),
    ]);
}

#[tokio::test]
async fn names_the_players_of_a_stored_game() {
    let stage = Stage::new().await;
    store_game(&stage);
    let view = view(&stage).await;
    let roster = stage.app.roster(&view).await.unwrap();
    assert_eq!(roster.source, Source::SourceTv);
    let found = stage.app.notable_players(&view, &roster, true).await.unwrap();
    // Account 12 is only known in another channel, so its name comes from Steam.
    let expected = "All Pick [3465 · Legend☆3 avg]: 🇺🇦 Pro (Anti-Mage) · 🇸🇪 Steam 12 (Axe)";
    assert_eq!(found.description, expected);
    let first = json!({
        "account_id": 11, "country_code": "UA", "heroId": 1, "heroName": "Anti-Mage",
        "isMe": false, "name": "Pro", "position": 0
    });
    assert_eq!(found.players[0], first);
}

#[tokio::test]
async fn keeps_heroes_from_a_clip_that_have_no_name() {
    let account = json!([{ "leaderboard_rank": 42, "mmr": 9000, "name": "Anna",
        "steam32Id": STEAM_ID }]);
    let stage = Stage::with(json!({ "SteamAccount": account })).await;
    let view = view(&stage).await;
    let hero = |id: u32, name: Value, rank: u32| json!({ "hero_id": id, "match_score": 0.9, "player_name": name, "rank": rank });
    let answer = json!({
        "heroes": [hero(1, json!("x"), 100), hero(2, json!("Bob"), 201), hero(3, Value::Null, 0)],
        "match_id": "7"
    });
    // The proxy fails for a moment while Vision restarts.
    stage.twitch.lock().unwrap().vision = vec![(502, Value::Null), (200, answer)];
    let roster = stage.app.roster(&view).await.unwrap();
    assert_eq!(roster.source, Source::VisionHeroes);
    let found = stage.app.notable_players(&view, &roster, true).await.unwrap();
    assert_eq!(found.description, "[#151 avg]: Anna (Anti-Mage) · Bob (Axe) · Player 3 (Bane)");
    assert_eq!(found.players[0]["isMe"], true);
}

#[tokio::test]
async fn shows_known_players_to_the_viewers_of_a_spectator() {
    let stage = Stage::new().await;
    store_game(&stage);
    let team = |first: u32| json!({ "player0": { "id": first } });
    let spectating = json!({
        "hero": { "team2": team(1), "team3": { "player5": { "id": 2 } } },
        "player": {
            "team2": { "player0": { "accountid": "11" } }, "team3": { "player5": {} },
            "team_name": "spectator"
        }
    });
    stage.send("7", spectating).await;
    assert_eq!(stage.overlay("block")[0]["type"], "spectator");
    let shown = stage.next_overlay("notable-players").await;
    assert_eq!(shown[0][0]["name"], "Pro");
    stage.run_delayed().await;
    assert_eq!(stage.overlay("notable-players"), [Value::Null]);
}

#[tokio::test]
async fn announces_other_streamers_once_per_match() {
    let settings = json!([{ "key": "streamersAnnounce", "value": true }]);
    let stage = Stage::with(json!({ "settings": settings })).await;
    let row = |user: &str| json!({ "id": user, "matchId": "7", "userId": user });
    stage.tables.lock().unwrap().insert("matches", [row("b"), row("c")]);
    stage.play("7", json!({})).await;
    stage.run_delayed().await;
    let text = "By the way, 2 other Dotabod streamers are in this match";
    let told = |chat: Vec<String>| chat.iter().filter(|line| *line == text).count();
    assert_eq!(told(stage.chat()), 1);
    let players = stage.app.roster(&stage.channel().view()).await.unwrap().players;
    assert_eq!(stage.app.other_streamers(Some("7"), &players, TOKEN).await, 2);
}
