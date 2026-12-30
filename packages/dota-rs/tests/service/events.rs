//! What chat and the overlay are told about a match.

use std::time::Duration;

use serde_json::{json, Value};

use crate::stage::{Stage, STEAM_ID};

const STATE: &str = "DOTA_GAMERULES_STATE_";

/// A stage in the middle of a match, with nothing left to say about its start.
async fn in_match(changes: Value) -> Stage {
    let stage = Stage::with(changes).await;
    stage.play("1", json!({})).await;
    stage.chat();
    stage.twitch_calls();
    stage
}

/// What chat says about a game event.
async fn say(stage: &Stage, event: Value) -> Vec<String> {
    stage.send("1", json!({ "events": [event] })).await;
    stage.run_delayed().await;
    stage.chat()
}

fn immortal() -> Value {
    json!({ "SteamAccount": [{ "leaderboard_rank": 42, "mmr": 9000, "name": "Anna",
        "steam32Id": STEAM_ID }] })
}

#[tokio::test]
async fn times_roshan_and_the_aegis() {
    let stage = in_match(json!({})).await;
    let killed = json!({ "event_type": "roshan_killed", "game_time": 190 });
    let chat = say(&stage, killed.clone()).await;
    assert_eq!(chat.len(), 1, "{chat:?}");
    // Dota repeats the event in the next packets.
    assert!(say(&stage, killed).await.is_empty());
    assert_eq!(stage.overlay("roshan-killed").last().unwrap()["count"], 1);

    let aegis = json!({ "event_type": "aegis_picked_up", "game_time": 195, "player_id": 8 });
    // Nobody knows the hero, so the color of the slot has to do.
    assert_eq!(say(&stage, aegis).await, ["Green picked up the aegis!"]);
    let shown = stage.overlay("aegis-picked-up");
    assert_eq!(shown[0]["heroName"], "Green");
    assert!(shown[0].get("eventPlayerId").is_none());

    // Killing somebody else changes nothing.
    let kill = |victim: &str| {
        json!({ "player": { "kill_list": { victim: 1 } },
        "previously": { "player": { "kill_list": true } } })
    };
    stage.send("1", kill("victimid_3")).await;
    assert!(stage.overlay("aegis-picked-up").is_empty());
    stage.send("1", kill("victimid_8")).await;
    assert_eq!(stage.overlay("aegis-picked-up"), [json!({})]);
    assert_eq!(stage.redis.get("a:aegis"), None);
}

#[tokio::test]
async fn names_nobody_it_is_not_sure_about_at_high_mmr() {
    let stage = in_match(immortal()).await;
    let aegis = json!({ "event_type": "aegis_picked_up", "game_time": 195, "player_id": 8 });
    assert_eq!(say(&stage, aegis).await, ["Aegis picked up!"]);
    let denied = json!({ "event_type": "aegis_denied", "game_time": 196, "player_id": 8 });
    assert_eq!(say(&stage, denied).await, ["Aegis denied ICANT"]);
    let tip = json!({ "event_type": "tip", "game_time": 197, "receiver_player_id": 3,
        "sender_player_id": 1 });
    assert_eq!(say(&stage, tip).await, ["We got tipped ICANT"]);
}

#[tokio::test]
async fn tells_who_tipped_whom() {
    let stage = in_match(json!({})).await;
    let tip = |sender: u32, receiver: u32, time: u32| {
        json!({ "event_type": "tip", "game_time": time, "receiver_player_id": receiver,
            "sender_player_id": sender })
    };
    assert_eq!(say(&stage, tip(1, 3, 1)).await, ["The tip from Teal ICANT"]);
    assert_eq!(say(&stage, tip(3, 8, 2)).await, ["We tipping Green PepeLaugh"]);
    assert!(say(&stage, tip(1, 2, 3)).await.is_empty());
}

#[tokio::test]
async fn teases_a_streamer_whose_team_smoked_alone() {
    let stage = in_match(json!({})).await;
    let smoke = |player: i32, time: u32| {
        let data = json!({ "playerid1": player, "type": "CHAT_MESSAGE_SMOKE_ACTIVATED" });
        json!({ "data": data.to_string(), "event_type": "generic_event", "game_time": time })
    };
    assert_eq!(say(&stage, smoke(0, 1)).await, ["team smoking without you HAH"]);
    // Cast by the streamer, or by the other team.
    assert!(say(&stage, smoke(3, 2)).await.is_empty());
    assert!(say(&stage, smoke(7, 3)).await.is_empty());
    for hero in [json!({ "smoked": true }), json!({ "alive": false })] {
        stage.send("1", json!({ "events": [smoke(0, 4)], "hero": hero })).await;
        stage.send("1", json!({ "hero": hero })).await;
        stage.run_delayed().await;
        assert!(stage.chat().is_empty());
    }
}

#[tokio::test]
async fn reacts_to_changes_of_the_streamers_hero() {
    let stage = in_match(json!({})).await;
    let change = async |changes: Value| {
        stage.send("1", changes).await;
        stage.run_delayed().await;
        stage.chat()
    };
    let paused = json!({ "map": { "paused": true }, "previously": { "map": { "paused": false } } });
    assert_eq!(change(paused).await, ["PauseChamp Who paused the game?"]);
    assert_eq!(stage.overlay("paused"), [json!(true)]);
    let smoked =
        json!({ "hero": { "smoked": true }, "previously": { "hero": { "smoked": false } } });
    assert_eq!(change(smoked).await, ["Shush Anti-Mage is smoked!"]);
    let streak = |now: u32, before: u32| {
        json!({ "player": { "kill_streak": now },
            "previously": { "player": { "kill_streak": before } } })
    };
    assert!(change(streak(3, 2)).await.is_empty());
    // Only the longest one of a series is worth a message.
    stage.send("1", streak(4, 3)).await;
    assert_eq!(change(streak(5, 4)).await, ["Anti-Mage has a 5 kill streak POGGIES"]);
    assert_eq!(change(streak(0, 5)).await, ["Anti-Mage lost the 5 kill streak BibleThump"]);
    let died = json!({ "map": { "dire_score": 1, "radiant_score": 0 },
        "player": { "deaths": 1 }, "previously": { "player": { "deaths": 0 } } });
    assert_eq!(change(died).await, ["Anti-Mage giving up first blood PepeLaugh"]);
}

#[tokio::test]
async fn reminds_of_an_unused_midas_across_a_restart() {
    let mut stage = in_match(json!({})).await;
    let inventory = |charges: u32| {
        let mut items = json!({ "teleport0": { "name": "item_tpscroll", "purchaser": 3 } });
        for slot in 0..16 {
            items[format!("slot{slot}")] = json!({ "name": "empty" });
        }
        items["slot0"] = json!({ "charges": charges, "name": "item_hand_of_midas" });
        items
    };
    // The scroll has to come last, as in Dota.
    let packet = |charges: u32| {
        let mut items = inventory(charges);
        let scroll = items.as_object_mut().unwrap().shift_remove("teleport0").unwrap();
        items["teleport0"] = scroll;
        json!({ "items": items })
    };
    let send = async |stage: &Stage, charges: u32| {
        let mut full = stage.packet("1", json!({ "items": null }));
        full["items"] = packet(charges)["items"].clone();
        stage.app.receive(full.as_object().unwrap().clone()).await;
        stage.settle().await;
        stage.run_delayed().await;
        stage.chat()
    };
    assert!(send(&stage, 2).await.is_empty());
    let key = "a:passiveMidas";
    let stored: Value = serde_json::from_str(&stage.redis.get(key).unwrap()).unwrap();
    let since = stored["firstNoticedPassive"].as_i64().unwrap() - 11_000;
    let earlier = json!({ "firstNoticedPassive": since, "told": 0 }).to_string();
    stage.redis.data.lock().unwrap().insert(key.to_owned(), earlier);
    stage.restart().await;
    assert_eq!(send(&stage, 2).await, ["massivePIDAS Use your midas"]);
    assert!(send(&stage, 2).await.is_empty());
    assert_eq!(send(&stage, 1).await, ["Midas was finally used, 10 seconds late Madge"]);
}

#[tokio::test]
async fn shows_the_cosmetics_only_once_every_player_sees_the_hero() {
    let stage = Stage::new().await;
    let worn = json!({ "wearable0": 5867, "wearable1": 98 });
    let state = |name: &str, previously: Value| {
        json!({ "map": { "game_state": format!("{STATE}{name}") }, "previously": previously,
            "wearables": worn })
    };
    stage.send("1", state("HERO_SELECTION", json!({ "hero": { "id": -1 } }))).await;
    let loadouts = || stage.tables.lock().unwrap().all("cosmetic_loadouts");
    assert!(loadouts().is_empty());
    let changed = json!({ "map": { "game_state": format!("{STATE}HERO_SELECTION") } });
    stage.send("1", state("STRATEGY_TIME", changed.clone())).await;
    stage.send("1", state("STRATEGY_TIME", changed)).await;
    assert_eq!(loadouts()[0]["items"][0]["name"], "Iceforged Hair");
    stage.run_delayed().await;
    let chat = stage.chat();
    let expected =
        "Playing Anti-Mage Pog new card unlocked, 1 cosmetic saved → dotabod.com/anna/set";
    assert_eq!(chat.iter().filter(|line| *line == expected).count(), 1, "{chat:?}");
    let news = chat.iter().filter(|line| line.contains("New dotabod feature"));
    assert_eq!(news.count(), 1);
}

#[tokio::test]
async fn clips_the_draft_and_strategy_of_matches_that_valve_hides() {
    let stage = Stage::with(immortal()).await;
    let state = |name: &str, before: &str| {
        json!({ "map": { "game_state": format!("{STATE}{name}") },
            "previously": { "map": { "game_state": format!("{STATE}{before}") } } })
    };
    // The first packet of a match does not say that the state changed.
    let draft = json!({ "map": { "game_state": format!("{STATE}PLAYER_DRAFT") } });
    stage.send("1", draft.clone()).await;
    stage.send("1", draft).await;
    stage.send("1", state("STRATEGY_TIME", "PLAYER_DRAFT")).await;
    let stored = stage.redis.timed.lock().unwrap().clone();
    assert_eq!(stored.len(), 2, "{stored:?}");
    let first: Value = serde_json::from_str(&stored[0]).unwrap();
    assert_eq!((&first["detectPath"], &first["matchId"]), (&json!("detect_draft"), &json!("1")));
    let strategy: Value = serde_json::from_str(&stored[1]).unwrap();
    let options = json!({ "durationSeconds": 60, "initialDelayMs": 20_000, "maxAttempts": 3,
        "pollAttempts": 4, "pollIntervalMs": 5000 });
    assert_eq!(strategy["opts"], options);
}

#[tokio::test]
async fn creates_a_clip_once_even_after_a_restart() {
    let mut stage = Stage::with(immortal()).await;
    let now = jiff::Timestamp::now().as_millisecond();
    let clip = |id: &str, at: i64| {
        json!({ "accountId": "7", "detectPath": "detect_draft", "executeAt": at, "id": id,
            "logContext": { "name": "anna", "state": "x" }, "logPrefix": "[Draft Clip]",
            "matchId": "5", "opts": {} })
        .to_string()
    };
    let members = [clip("late", now - 80_000), clip("too late", now - 91_000), "x".to_owned()];
    stage.redis.timed.lock().unwrap().extend(members);
    stage.restart().await;
    stage.app.restore_clips().await;
    // As if the old process had not ended yet.
    stage.app.restore_clips().await;
    stage.run_delayed().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(stage.twitch_calls(), ["clip", "/detect_draft?clip_id=clip-1&match_id=5"]);
    assert!(stage.redis.timed.lock().unwrap().is_empty());
}

#[tokio::test]
async fn starts_the_streamers_commands_with_the_match() {
    let mut stage = Stage::new().await;
    stage.play("1", json!({})).await;
    stage.play("1", json!({})).await;
    assert!(stage.matches.try_recv().is_ok());
    assert!(stage.matches.try_recv().is_err());
}

#[tokio::test]
async fn translates_split_lines_once_and_gives_the_next_message_its_context() {
    let settings = ["autoTranslate", "translateOnOverlay"];
    let settings = settings.map(|key| json!({ "key": key, "value": true }));
    let stage = in_match(json!({ "settings": settings })).await;
    let players = json!([{ "accountid": 1, "heroid": 14, "playerid": 2 }]);
    let teams = json!([{ "players": players }, { "players": [] }]);
    let game = json!({ "match": { "match_id": "1" }, "teams": teams });
    stage.mongo.lock().unwrap().collections.insert("delayedGames", vec![game]);
    stage.twitch.lock().unwrap().translations =
        vec!["Let's take Roshan and finish", "They took it"];
    let write = async |player: i64, text: &str| {
        let event = json!({
            "channel_type": 11, "event_type": "chat_message", "game_time": 200, "message": text,
            "player_id": player
        });
        stage.send("1", json!({ "events": [event] })).await;
    };
    let after_a_while = async || {
        stage.pass(Duration::from_secs(6)).await;
        let shown = stage.next_overlay("chatMessage").await;
        stage.run_delayed().await;
        let shown: Vec<_> = shown.iter().map(|event| event["message"].clone()).collect();
        (shown, stage.chat())
    };

    write(2, "го рошу").await;
    write(3, "gg").await;
    write(2, "и закончим").await;
    assert!(stage.twitch.lock().unwrap().translated.is_empty());
    let in_chat = |text: &str| format!("{text} (translation of in-game chat)");
    let first = "Pudge: Let's take Roshan and finish";
    assert_eq!(after_a_while().await, (vec![json!(first)], vec![in_chat(first)]));
    write(2, "забрали").await;
    let second = "Pudge: They took it";
    assert_eq!(after_a_while().await, (vec![json!(second)], vec![in_chat(second)]));

    let asked = stage.twitch.lock().unwrap().translated.clone();
    let texts: Vec<_> = asked.iter().map(|(text, _)| text.as_str()).collect();
    assert_eq!(texts, ["давай рошу и закончим", "забрали"]);
    let context = &asked[1].1;
    let expected = "\nHeroes in this match: Pudge.\nго рошу и закончим\ngg";
    assert!(context.ends_with(expected), "{context}");
}
