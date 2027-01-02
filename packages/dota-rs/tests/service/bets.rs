//! A bet has to open once, close once with the right winner and change MMR once, whatever Redis,
//! Twitch, the database and the streamer do in between. Most of these happened in production.

use std::time::Duration;

use serde_json::{json, Value};

use crate::stage::{Stage, PLAYING, POST_GAME, STEAM_ID, TOKEN};

const OPEN: &str = "open prediction-1 Will we win with Anti-Mage";
const NOTHING: [&str; 0] = [];

fn menu() -> Value {
    json!({ "map": { "game_state": "", "matchid": "" } })
}

fn valve(outcome: u32) -> Value {
    json!({
        "dire_score": 20, "lobby_type": 7, "match_outcome": outcome, "radiant_score": 30,
        "players": [{ "account_id": STEAM_ID, "assists": 7, "deaths": 3, "hero_id": 1,
            "kills": 12, "player_slot": 0, "team_number": 0 }]
    })
}

#[tokio::test]
async fn opens_one_bet_and_pays_it_out_once() {
    let stage = Stage::new().await;
    stage.play("101", json!({})).await;
    stage.play("101", json!({})).await;
    assert_eq!(stage.twitch_calls(), [OPEN]);
    let row = stage.row("101");
    let expected = json!([null, "prediction-1", "radiant", "npc_dota_hero_antimage", STEAM_ID]);
    let columns = ["won", "predictionId", "myTeam", "hero_name", "steam32Id"];
    assert_eq!(json!(columns.map(|key| &row[key])), expected);
    let chat = stage.chat();
    assert_eq!(chat.iter().filter(|line| line.starts_with("Match data found")).count(), 1);
    assert_eq!(chat.iter().filter(|line| *line == "Bets open peepoGamble").count(), 1);

    stage.win("101", "radiant").await;
    stage.send("101", json!({ "map": { "game_state": POST_GAME, "win_team": "radiant" } })).await;
    assert_eq!(stage.twitch_calls(), NOTHING);
    stage.run_delayed().await;
    assert_eq!(stage.twitch_calls(), ["end prediction-1 won"]);
    assert_eq!(stage.chat(), ["We have won Happi go next"]);
    let row = stage.row("101");
    assert_eq!(
        (&row["won"], &row["lobby_type"], &row["game_mode"]),
        (&json!(true), &json!(7), &json!(22))
    );
    assert_eq!(row["kda"], json!({ "assists": 5, "deaths": 2, "kills": 9 }));
    assert_eq!(stage.mmr(), 3025);
    assert_eq!(stage.redis.get("a:matchId"), None);

    // The next match starts from nothing.
    stage.play("102", json!({})).await;
    stage.win("102", "dire").await;
    stage.run_delayed().await;
    let calls = stage.twitch_calls();
    assert_eq!(calls, ["open prediction-2 Will we win with Anti-Mage", "end prediction-2 lost"]);
    assert_eq!(stage.mmr(), 3000);
}

#[tokio::test]
async fn announces_each_match_once_when_two_games_take_turns() {
    let stage = Stage::new().await;
    for match_id in ["101", "102", "101", "102"] {
        stage.play(match_id, json!({})).await;
    }
    let chat = stage.chat();
    assert_eq!(chat.iter().filter(|line| line.starts_with("Match data found")).count(), 2);
}

#[tokio::test]
async fn opens_one_bet_after_an_outage_for_a_match_that_starts_during_it() {
    let stage = Stage::new().await;
    stage.app.find(dotabod_dota::accounts::Who::Token(TOKEN)).await.unwrap();
    stage.redis.stop(&stage.app.store).await;
    stage.play("101", json!({})).await;
    assert_eq!(stage.twitch_calls(), NOTHING);
    stage.redis.resume(&stage.app.store).await;
    stage.play("101", json!({})).await;
    stage.play("101", json!({})).await;
    assert_eq!(stage.twitch_calls(), [OPEN]);
    assert_eq!(stage.row("101")["won"], Value::Null);
    let chat = stage.chat();
    assert_eq!(chat.iter().filter(|line| line.starts_with("Match data found")).count(), 1);
}

#[tokio::test]
async fn an_outage_does_not_make_a_running_match_new() {
    let stage = Stage::new().await;
    stage.play("102", json!({})).await;
    stage.redis.stop(&stage.app.store).await;
    stage.play("102", json!({})).await;
    stage.redis.resume(&stage.app.store).await;
    stage.play("102", json!({})).await;
    assert_eq!(stage.twitch_calls(), [OPEN]);
    assert_eq!(stage.row("102")["won"], Value::Null);
}

#[tokio::test]
async fn closes_a_match_that_ended_during_an_outage() {
    let stage = Stage::new().await;
    stage.play("103", json!({})).await;
    stage.redis.stop(&stage.app.store).await;
    stage.win("103", "radiant").await;
    let ended = json!({ "map": { "game_state": POST_GAME, "win_team": "radiant" } });
    stage.play("103", ended.clone()).await;
    assert_eq!(stage.row("103")["won"], Value::Null);
    stage.redis.resume(&stage.app.store).await;
    stage.play("103", ended.clone()).await;
    stage.play("103", ended).await;
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 won"]);
    assert_eq!((stage.row("103")["won"].clone(), stage.mmr()), (json!(true), json!(3025)));
}

#[tokio::test]
async fn a_match_left_during_an_outage_is_looked_up_afterwards() {
    let stage = Stage::new().await;
    stage.play("108", json!({})).await;
    // The Twitch extension already shows nothing.
    let last = ("a:lastMessage".to_owned(), "null".to_owned());
    stage.redis.data.lock().unwrap().extend([last]);
    stage.steam.lock().unwrap().matches = vec![valve(3)];
    let asked = || stage.steam.lock().unwrap().asked.clone();
    stage.redis.stop(&stage.app.store).await;
    stage.play("", menu()).await;
    // A restarted Redis accepts connections before it can answer.
    stage.redis.rejected.lock().unwrap().push("a:");
    stage.redis.resume(&stage.app.store).await;
    stage.play("", menu()).await;
    assert_eq!(asked(), NOTHING);
    stage.redis.rejected.lock().unwrap().clear();
    stage.play("", menu()).await;
    assert_eq!(asked(), ["match 108"]);
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 lost"]);
    let row = stage.row("108");
    assert_eq!((&row["won"], &row["radiant_score"]), (&json!(false), &json!(30)));
    assert_eq!(row["kda"], json!({ "assists": 7, "deaths": 3, "kills": 12 }));
}

#[tokio::test]
async fn does_not_close_a_match_again_when_its_cleanup_failed() {
    let stage = Stage::new().await;
    stage.play("104", json!({})).await;
    stage.win("104", "radiant").await;
    stage.redis.stop(&stage.app.store).await;
    stage.run_delayed().await;
    stage.redis.resume(&stage.app.store).await;
    // An overlay that connects again asks for the current state.
    stage.app.overlay_connected(TOKEN).await;
    stage.play("104", json!({ "map": { "game_state": POST_GAME, "win_team": "radiant" } })).await;
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 won"]);
    assert_eq!(stage.mmr(), 3025);
}

#[tokio::test]
async fn closes_a_match_later_if_redis_fails_halfway() {
    let stage = Stage::new().await;
    stage.play("127", json!({})).await;
    stage.redis.rejected.lock().unwrap().push("a:playingTeam");
    stage.win("127", "radiant").await;
    assert_eq!(stage.row("127")["won"], Value::Null);
    stage.redis.rejected.lock().unwrap().clear();
    stage.play("127", json!({ "map": { "game_state": POST_GAME, "win_team": "radiant" } })).await;
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 won"]);
    assert_eq!(stage.mmr(), 3025);
}

#[tokio::test]
async fn closes_a_match_from_the_menu_if_redis_failed_halfway() {
    let stage = Stage::new().await;
    stage.play("129", json!({})).await;
    stage.steam.lock().unwrap().matches = vec![valve(2)];
    // Read last, once Steam has named the winner.
    stage.redis.rejected.lock().unwrap().push(":lobbyType");
    stage.play("", menu()).await;
    stage.play("", menu()).await;
    assert_eq!(stage.row("129")["won"], Value::Null);
    stage.redis.rejected.lock().unwrap().clear();
    stage.play("", menu()).await;
    stage.play("", menu()).await;
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 won"]);
    assert_eq!(stage.mmr(), 3025);
}

#[tokio::test]
async fn does_not_give_a_missed_match_the_result_of_the_next_one() {
    let stage = Stage::new().await;
    stage.play("105", json!({})).await;
    stage.redis.stop(&stage.app.store).await;
    stage.play("106", json!({})).await;
    stage.redis.resume(&stage.app.store).await;
    stage.win("106", "radiant").await;
    assert_eq!(stage.row("105")["won"], Value::Null);
    assert_eq!((stage.twitch_calls(), stage.mmr()), (vec![OPEN.to_owned()], json!(3000)));
}

#[tokio::test]
async fn a_restart_neither_opens_nor_closes_a_bet_twice() {
    let mut stage = Stage::new().await;
    stage.play("107", json!({})).await;
    stage.restart().await;
    stage.play("107", json!({})).await;
    assert_eq!(stage.twitch_calls(), [OPEN]);
    stage.win("107", "radiant").await;
    stage.run_delayed().await;
    assert_eq!(stage.twitch_calls(), ["end prediction-1 won"]);
    stage.restart().await;
    stage.play("107", json!({ "map": { "game_state": POST_GAME, "win_team": "radiant" } })).await;
    assert_eq!(stage.twitch_calls(), NOTHING);
    assert_eq!(stage.mmr(), 3025);
}

#[tokio::test]
async fn a_restart_before_the_payout_neither_loses_it_nor_changes_mmr_again() {
    let mut stage = Stage::new().await;
    stage.play("128", json!({})).await;
    stage.win("128", "radiant").await;
    assert_eq!((stage.row("128")["won"].clone(), stage.mmr()), (json!(true), json!(3025)));
    stage.restart().await;
    stage.play("128", json!({ "map": { "game_state": POST_GAME, "win_team": "radiant" } })).await;
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 won"]);
    assert_eq!(stage.mmr(), 3025);
    assert_eq!(stage.redis.get("a:matchId"), None);
}

#[tokio::test]
async fn finds_the_bet_of_a_match_that_redis_forgot() {
    let stage = Stage::new().await;
    let row = json!({
        "id": "m1", "matchId": "109", "myTeam": "dire", "predictionId": "p", "userId": TOKEN
    });
    stage.tables.lock().unwrap().insert("matches", [row]);
    stage.play("109", json!({})).await;
    assert_eq!(stage.twitch_calls(), NOTHING);
    assert_eq!(stage.redis.get("a:matchId").as_deref(), Some("109"));
    assert_eq!(stage.redis.get("a:playingTeam").as_deref(), Some("dire"));
}

#[tokio::test]
async fn waits_with_a_bet_until_the_database_says_there_is_none() {
    let stage = Stage::new().await;
    for _ in 0..2 {
        stage.send("110", json!({ "hero": { "name": "" } })).await;
    }
    // With a hero, the next query is the one for an existing bet.
    stage.tables.lock().unwrap().failures.push((500, ""));
    stage.send("110", json!({})).await;
    assert_eq!(stage.redis.get("a:matchId"), None);
    stage.play("110", json!({})).await;
    assert_eq!(stage.twitch_calls(), [OPEN]);
}

#[tokio::test]
async fn uses_the_match_that_the_bet_was_meant_for() {
    let stage = Stage::new().await;
    for _ in 0..3 {
        stage.send("111", json!({ "player": { "team_name": "dire" } })).await;
    }
    // The draft was abandoned, but the delayed bet still runs.
    stage.send("111", json!({ "hero": null, "map": null, "player": null })).await;
    stage.run_delayed().await;
    let row = stage.row("111");
    assert_eq!((&row["myTeam"], &row["predictionId"]), (&json!("dire"), &json!("prediction-1")));
}

#[tokio::test]
async fn a_reset_cancels_a_bet_that_is_not_open_yet() {
    let stage = Stage::new().await;
    for _ in 0..3 {
        stage.send("112", json!({})).await;
    }
    stage.app.reset_match(&stage.channel()).await;
    stage.run_delayed().await;
    assert_eq!((stage.twitch_calls(), stage.row("112")), (vec![], Value::Null));
}

#[tokio::test]
async fn keeps_the_match_when_twitch_opens_no_prediction() {
    for (status, message, error_is_told) in [
        (403, "not allowed", false),
        (400, "prediction event already active, only one allowed at a time", false),
    ] {
        let stage = Stage::new().await;
        stage.twitch.lock().unwrap().refusals.push((status, message));
        stage.play("113", json!({})).await;
        stage.play("113", json!({})).await;
        assert_eq!(stage.twitch_calls(), NOTHING, "{message}");
        assert_eq!(stage.row("113")["predictionId"], Value::Null);
        assert_eq!(stage.chat().iter().any(|line| line.contains("Bets open")), error_is_told);
        stage.win("113", "radiant").await;
        stage.run_delayed().await;
        assert_eq!((stage.row("113")["won"].clone(), stage.mmr()), (json!(true), json!(3025)));
        assert_eq!(stage.twitch_calls(), NOTHING);
        assert_eq!(stage.redis.get("a:matchId"), None);
    }
}

#[tokio::test]
async fn turns_bets_off_without_channel_points() {
    let stage = Stage::new().await;
    let refusal = (400, "channel points not enabled for this channel");
    stage.twitch.lock().unwrap().refusals.push(refusal);
    stage.play("114", json!({})).await;
    let settings = stage.tables.lock().unwrap().all("settings");
    let bets = settings.iter().find(|row| row["key"] == "bets").unwrap();
    assert_eq!((&bets["value"], &bets["disable_reason"]), (&json!(false), &json!("API_ERROR")));
}

#[tokio::test]
async fn opens_bets_for_heroes_that_are_new() {
    let stage = Stage::new().await;
    let hero = json!({ "id": 999, "name": "npc_dota_hero_future_champ" });
    stage.play("115", json!({ "hero": hero })).await;
    assert_eq!(stage.twitch_calls(), ["open prediction-1 Will we win with Future Champ"]);
}

#[tokio::test]
async fn never_pays_out_a_prediction_of_the_streamer() {
    let stage = Stage::new().await;
    stage.play("116", json!({})).await;
    let own = json!({
        "id": "own", "status": "ACTIVE",
        "outcomes": [{ "id": "x", "users": 3 }, { "id": "y", "users": 4 }]
    });
    {
        let mut twitch = stage.twitch.lock().unwrap();
        twitch.predictions[0]["status"] = json!("CANCELED");
        twitch.predictions.insert(0, own);
    }
    stage.win("116", "radiant").await;
    stage.run_delayed().await;
    assert_eq!(stage.twitch_calls(), [OPEN]);
}

#[tokio::test]
async fn refunds_one_sided_bets_if_the_streamer_wants_that() {
    for (wanted, expected) in [(true, "end prediction-1 CANCELED"), (false, "end prediction-1 won")]
    {
        let settings = json!([{ "key": "discardZeroBets", "value": wanted }]);
        let stage = Stage::with(json!({ "settings": settings })).await;
        stage.play("117", json!({})).await;
        stage.twitch.lock().unwrap().predictions[0]["outcomes"][1]["users"] = json!(0);
        stage.win("117", "radiant").await;
        stage.run_delayed().await;
        assert_eq!(stage.twitch_calls(), [OPEN, expected]);
    }
}

#[tokio::test]
async fn takes_the_winner_from_a_later_packet() {
    let stage = Stage::new().await;
    stage.play("118", json!({ "player": { "team_name": "dire" } })).await;
    // The packet that announced the winner was lost, and its changes with it.
    let map = json!({ "game_state": POST_GAME, "win_team": "dire" });
    stage.send("118", json!({ "map": map, "player": { "team_name": "dire" } })).await;
    stage.run_delayed().await;
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 won"]);
    assert!(stage.steam.lock().unwrap().asked.is_empty());
}

#[tokio::test]
async fn asks_steam_again_until_it_knows_the_winner() {
    let stage = Stage::new().await;
    stage.play("119", json!({})).await;
    stage.steam.lock().unwrap().matches = vec![Value::Null, valve(2)];
    stage.send("119", json!({ "map": { "game_state": POST_GAME } })).await;
    let row = stage.row("119");
    assert_eq!((&row["won"], &row["kda"]["kills"]), (&Value::Null, &json!(9)));
    assert_eq!(stage.steam.lock().unwrap().asked, ["match 119"]);
    stage.pass(Duration::from_secs(30)).await;
    stage.run_delayed().await;
    assert_eq!(stage.steam.lock().unwrap().asked.len(), 2);
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 won"]);
    assert_eq!(stage.mmr(), 3025);
}

#[tokio::test]
async fn a_streamer_who_comes_back_keeps_the_bet_and_may_leave_again() {
    let stage = Stage::new().await;
    stage.play("120", json!({})).await;
    stage.steam.lock().unwrap().matches = vec![Value::Null];
    stage.send("120", json!({ "map": { "game_state": POST_GAME } })).await;
    stage.send("120", json!({ "map": { "game_state": PLAYING } })).await;
    stage.pass(Duration::from_secs(30)).await;
    stage.settle().await;
    assert_eq!(stage.steam.lock().unwrap().asked.len(), 1);
    stage.steam.lock().unwrap().matches = vec![valve(3)];
    stage.send("120", json!({ "map": { "game_state": POST_GAME } })).await;
    stage.run_delayed().await;
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 lost"]);
}

#[tokio::test]
async fn refunds_a_match_that_valve_did_not_score() {
    let stage = Stage::new().await;
    stage.play("121", json!({})).await;
    stage.chat();
    stage.steam.lock().unwrap().matches = vec![valve(68)];
    stage.send("121", json!({ "map": { "game_state": POST_GAME } })).await;
    stage.run_delayed().await;
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 CANCELED"]);
    let text = "Match not scored D: Not adding or removing MMR for match 121.";
    assert_eq!((stage.chat(), stage.mmr()), (vec![text.to_owned()], json!(3000)));
    assert_eq!(stage.row("121")["predictionId"], Value::Null);
    assert!(stage.redis.get("a:121:unresolvedReminderSent").is_some());
}

#[tokio::test]
async fn a_lobby_without_a_score_is_not_a_result() {
    let stage = Stage::new().await;
    let zero = json!({ "map": { "dire_score": 0, "radiant_score": 0 } });
    stage.play("122", zero).await;
    let map = json!({
        "dire_score": 0, "game_state": POST_GAME, "radiant_score": 0, "win_team": "radiant"
    });
    let before = json!({ "map": { "win_team": "none" } });
    stage.send("122", json!({ "map": map, "previously": before })).await;
    stage.run_delayed().await;
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 CANCELED"]);
    assert_eq!((stage.row("122")["won"].clone(), stage.mmr()), (Value::Null, json!(3000)));
}

#[tokio::test]
async fn asks_moderators_about_matches_that_valve_hides() {
    let account = json!([{ "leaderboard_rank": 42, "mmr": 9000, "name": "Anna",
        "steam32Id": STEAM_ID }]);
    let stage = Stage::with(json!({ "SteamAccount": account })).await;
    stage.play("123", json!({})).await;
    stage.chat();
    // Without the note in Redis, !won still finds the latest match.
    stage.redis.rejected.lock().unwrap().push("pendingManualResolution");
    let left = json!({ "map": { "dire_score": 0, "game_state": POST_GAME, "game_time": 0,
        "radiant_score": 0 }, "player": { "assists": 0, "deaths": 0, "kills": 0 } });
    stage.send("123", left).await;
    stage.run_delayed().await;
    assert!(stage.steam.lock().unwrap().asked.is_empty());
    let chat = stage.chat();
    assert_eq!(chat.len(), 1, "{chat:?}");
    assert!(chat[0].contains("123 (Anti-Mage, 9/2/5, 3-4, 3:1"), "{chat:?}");
    stage.redis.rejected.lock().unwrap().clear();
    stage.app.close_bets(&stage.channel(), Some(dotabod_dota::bets::Team::Radiant), None).await;
    assert_eq!(stage.row("123")["won"], Value::Null, "0-0 is no result");
}

#[tokio::test]
async fn refunds_a_match_that_moderators_never_resolved() {
    let stage = Stage::new().await;
    stage.play("124", json!({})).await;
    let pending = r#"{"matchId":"124","timestamp":1}"#.to_owned();
    stage.redis.data.lock().unwrap().insert("a:pendingManualResolution".to_owned(), pending);
    stage.play("125", json!({})).await;
    let calls = stage.twitch_calls();
    let second = "open prediction-2 Will we win with Anti-Mage";
    assert_eq!(calls, [OPEN, "end prediction-1 CANCELED", second]);
}

#[tokio::test]
async fn a_new_hero_gets_a_new_bet() {
    let stage = Stage::new().await;
    stage.play("126", json!({})).await;
    stage.chat();
    let swap = json!({
        "hero": { "id": 14, "name": "npc_dota_hero_pudge" },
        "previously": { "hero": { "id": 1, "name": "npc_dota_hero_antimage" } }
    });
    stage.send("126", swap).await;
    // At once, because viewers bet on the wrong hero.
    assert_eq!(stage.twitch_calls(), [OPEN, "end prediction-1 CANCELED"]);
    stage.run_delayed().await;
    assert_eq!(stage.twitch_calls(), ["open prediction-2 Will we win with Pudge"]);
    let row = stage.row("126");
    let expected = (&json!("npc_dota_hero_pudge"), &json!("prediction-2"));
    assert_eq!((&row["hero_name"], &row["predictionId"]), expected);
    let chat = stage.chat();
    assert!(chat.iter().any(|line| line.contains("Bets for Anti-Mage refunded")), "{chat:?}");
    stage.win("126", "radiant").await;
    stage.run_delayed().await;
    assert_eq!(stage.twitch_calls(), ["end prediction-2 won"]);
}

#[tokio::test]
async fn corrects_an_earlier_match() {
    let stage = Stage::new().await;
    let now = jiff::Timestamp::now().to_string();
    let row = |id: &str, won: Value, prediction: &str| {
        json!({
            "created_at": now, "id": id, "is_party": false, "lobby_type": 7, "matchId": id,
            "predictionId": prediction, "steam32Id": STEAM_ID, "userId": TOKEN, "won": won
        })
    };
    let old = json!({ "created_at": "2020-01-01T00:00:00Z", "id": "3", "matchId": "3",
        "userId": TOKEN });
    let rows = [row("1", Value::Null, "p1"), row("2", json!(false), "p2"), old];
    stage.tables.lock().unwrap().insert("matches", rows);
    let outcomes = json!([{ "id": "won", "users": 1 }, { "id": "lost", "users": 1 }]);
    let open = |id: &str| json!({ "id": id, "outcomes": outcomes, "status": "LOCKED" });
    stage.twitch.lock().unwrap().predictions = vec![open("newer"), open("p1"), open("p2")];
    stage.steam.lock().unwrap().matches = vec![valve(2)];
    stage.app.find(dotabod_dota::accounts::Who::Token(TOKEN)).await.unwrap();
    let channel = stage.channel();
    let resolve = async |id: &str, won| {
        let answer = stage.app.resolve_match(&channel, id, won, "mod").await.unwrap();
        (answer, stage.mmr())
    };
    let answer = |text: &str, mmr: u32| (text.to_owned(), json!(mmr));
    let marked = "Match 1 manually marked as WON by @mod";
    assert_eq!(resolve("1", true).await, answer(marked, 3025));
    assert_eq!(stage.row("1")["radiant_score"], 30);
    let again = "Match 1 is already marked as WON PauseChamp";
    assert_eq!(resolve("1", true).await, answer(again, 3025));
    // The loss was already counted, so it takes twice as much to make it a win.
    let corrected = "Match 2 corrected from LOST to WON by @mod";
    assert_eq!(resolve("2", true).await, answer(corrected, 3075));
    assert_eq!(stage.row("2").get("radiant_score"), None);
    assert!(resolve("3", true).await.0.contains("too old to resolve"));
    assert!(resolve("4", true).await.0.contains("not found in current stream"));
    assert_eq!(stage.twitch_calls(), ["end p1 won"]);
}
