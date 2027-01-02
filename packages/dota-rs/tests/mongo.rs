//! The MongoDB calls of the commands, against a real server. Set `MONGO_TEST_URL` to run them,
//! such as to `mongodb://localhost/test`.

use dotabod_common::mongo::Mongo;
use dotabod_dota::commands::notables::Notables;
use serde_json::json;

fn connect() -> Option<Mongo> {
    std::env::var("MONGO_TEST_URL").ok().map(|url| Mongo::new(&url))
}

#[tokio::test]
async fn names_and_forgets_players() {
    let Some(mongo) = connect() else { return };
    let player = |name| json!({ "account_id": 4_294_967_295_u32, "addedBy": "m", "channel": "c1", "name": name });
    let key = json!({ "account_id": 4_294_967_295_u32, "channel": "c1" });
    mongo.remove(key.clone()).await.unwrap();
    mongo.save(player("First")).await.unwrap();
    mongo.save(player("Second")).await.unwrap();
    let found = mongo.find("notablePlayers", key.clone()).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!((&found[0]["name"], &found[0]["addedBy"]), (&json!("Second"), &json!("m")));
    assert!(found[0]["createdAt"].is_object(), "a date: {}", found[0]);
    assert!(mongo.remove(key.clone()).await.unwrap());
    assert!(!mongo.remove(key).await.unwrap());
}

#[tokio::test]
async fn finds_the_latest_games_of_a_player() {
    let Some(mongo) = connect() else { return };
    let account = 77_u32;
    for (id, players) in [
        ("g1", json!({ "players": [{ "accountid": account }] })),
        ("g2", json!({ "teams": [{ "players": [{ "accountid": account }] }] })),
        ("g3", json!({ "players": [{ "accountid": 1 }] })),
        ("g4", json!({ "players": [{ "accountid": account }] })),
    ] {
        let mut game = players;
        game["match"] = json!({ "match_id": id });
        mongo.upsert("delayedGames", json!({ "match.match_id": id }), game).await.unwrap();
        // The dates have to differ.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let filter = json!({ "$or": [
        { "players.accountid": account }, { "teams.players.accountid": account }
    ] });
    let found = mongo.latest("delayedGames", filter, 2).await.unwrap();
    let ids: Vec<_> = found.iter().map(|game| &game["match"]["match_id"]).collect();
    assert_eq!(ids, ["g4", "g2"]);
}
