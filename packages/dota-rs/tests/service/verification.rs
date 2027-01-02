use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use dotabod_common::database::Database;
use dotabod_common::socket_client::{Incoming, SocketClient};
use dotabod_common::time;
use dotabod_dota::verification::{Backfill, Match, Streamers, Verifier};
use jiff::{SignedDuration, Timestamp};
use serde_json::{json, Value};
use socketioxide::extract::{AckSender, Data, SocketRef};
use socketioxide::SocketIo;

use crate::database::{self, Shared};

const MATCH_ID: &str = "9053165578";

/// What the fake Steam service was asked, and how many answers fail first.
#[derive(Default)]
struct Steam {
    asked: Vec<String>,
    failures: usize,
}

/// Knows one match, which dire won with a private account on Lion.
async fn start_steam(failures: usize) -> (Arc<Mutex<Steam>>, SocketClient) {
    let steam = Arc::new(Mutex::new(Steam { failures, ..Steam::default() }));
    let (layer, io) = SocketIo::new_layer();
    let server = Arc::clone(&steam);
    io.ns("/", move |socket: SocketRef| {
        socket.on("getMatchMinimalDetails", move |Data(asked): Data<Value>, ack: AckSender| {
            let mut steam = server.lock().unwrap();
            let id = asked["match_id"].to_string();
            steam.asked.push(id.clone());
            let answer = if steam.failures > 0 {
                steam.failures -= 1;
                (json!("Steam not connected"), Value::Null)
            } else {
                let found = json!({
                    "dire_score": 41, "game_mode": 22, "lobby_type": 7, "match_outcome": 3,
                    "match_id": { "high": 2, "low": 463_230_986, "unsigned": true },
                    "players": [
                        { "account_id": 1, "hero_id": 100, "team_number": 0 },
                        { "account_id": 0, "hero_id": 26, "team_number": 1 }
                    ],
                    "radiant_score": 30
                });
                let matches = if id == MATCH_ID { vec![found] } else { vec![] };
                (Value::Null, json!({ "matches": matches }))
            };
            let _ = ack.send(&answer);
            async {}
        });
        async {}
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, Router::new().layer(layer)).await });
    let (client, mut events) = SocketClient::connect(&address);
    assert_eq!(events.recv().await, Some(Incoming::Connected));
    (steam, client)
}

fn ago(hours: i64) -> String {
    time::iso(Timestamp::now() - SignedDuration::from_hours(hours))
}

fn stored(id: &str, changes: Value) -> Value {
    let mut row = json!({
        "created_at": ago(1), "hero_name": "npc_dota_hero_lion", "id": id, "is_party": false,
        "lobby_type": null, "matchId": MATCH_ID, "myTeam": "dire", "predictionId": "p1",
        "steam32Id": 433_314_623, "updated_at": ago(1), "userId": "user-1", "verified_at": null,
        "won": null
    });
    row.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
    row
}

/// One streamer who is playing match 2.
#[derive(Default)]
struct Loaded(Mutex<Vec<String>>);

impl Streamers for Loaded {
    fn is_playing(&self, user_id: &str, match_id: &str) -> bool {
        (user_id, match_id) == ("user-2", "2")
    }

    async fn result_written(&self, row: &Match, won: bool, is_correction: bool) {
        let line = format!("{} {:?} {won} {is_correction}", row.user_id, row.lobby_type);
        self.0.lock().unwrap().push(line);
    }
}

async fn verify(
    rows: Vec<Value>,
    failures: usize,
    runs: usize,
) -> (Shared, Vec<String>, Vec<String>) {
    let (tables, database) = database::start().await;
    tables.lock().unwrap().insert("matches", rows);
    let (steam, client) = start_steam(failures).await;
    let (loaded, mut verifier) = (Loaded::default(), Verifier::default());
    for _ in 0..runs {
        verifier.run(&database, &client, &loaded).await;
    }
    let asked = steam.lock().unwrap().asked.clone();
    (tables, asked, loaded.0.into_inner().unwrap())
}

#[tokio::test]
async fn checks_only_finished_matches() {
    let just_now = json!({ "matchId": "3", "updated_at": ago(0), "won": true });
    let rows = vec![
        stored("a", json!({ "matchId": "1" })),
        stored("b", json!({ "matchId": "2", "userId": "user-2" })),
        stored("c", just_now),
        stored("d", json!({ "matchId": "4", "won": true })),
        stored("e", json!({ "created_at": ago(49), "matchId": "5" })),
    ];
    let (_, asked, _) = verify(rows, 0, 1).await;
    assert_eq!(asked, ["1", "4"]);
}

#[tokio::test]
async fn stops_while_valve_is_unavailable() {
    let rows = vec![stored("a", json!({})), stored("b", json!({ "matchId": "2" }))];
    let (tables, asked, _) = verify(rows, 1, 1).await;
    assert_eq!(asked, [MATCH_ID]);
    assert!(tables.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn gives_up_on_a_missing_match_after_six_hours() {
    let rows = vec![
        stored("old", json!({ "created_at": ago(7), "matchId": "1" })),
        stored("recent", json!({ "matchId": "2" })),
    ];
    let (tables, asked, _) = verify(rows, 0, 2).await;
    assert_eq!(asked, ["1", "2"], "a missing match is not asked for again right away");
    let tables = tables.lock().unwrap();
    assert_eq!(tables.row("matches", "old")["verification"], "not_found");
    assert_eq!(tables.row("matches", "recent")["verified_at"], Value::Null);
}

#[tokio::test]
async fn writes_a_missing_result_and_updates_the_streamer() {
    let (tables, _, updates) = verify(vec![stored("a", json!({}))], 0, 1).await;
    let row = tables.lock().unwrap().row("matches", "a");
    assert_eq!((&row["verification"], &row["won"]), (&json!("resolved"), &json!(true)));
    assert_eq!((&row["dire_score"], &row["radiant_score"]), (&json!(41), &json!(30)));
    assert_eq!(updates, ["user-1 Some(7) true false"]);
}

#[tokio::test]
async fn corrects_a_wrong_result_but_only_marks_a_right_one() {
    let rows = vec![stored("a", json!({ "won": false })), stored("b", json!({ "won": true }))];
    let (tables, _, updates) = verify(rows, 0, 1).await;
    let tables = tables.lock().unwrap();
    assert_eq!(tables.row("matches", "a")["verification"], "corrected");
    assert_eq!(tables.row("matches", "b")["verification"], "confirmed");
    assert_eq!(updates, ["user-1 Some(7) true true"]);
}

fn backfill<'a>(database: &'a Database, steam: &'a SocketClient, apply: bool) -> Backfill<'a> {
    Backfill {
        database,
        steam,
        since: "2026-10-01T00:00:00.000Z".to_owned(),
        until: "2026-10-21T00:00:00.000Z".to_owned(),
        unresolved_only: false,
        apply,
        spacing: Duration::ZERO,
        retry_after: Duration::ZERO,
    }
}

fn october() -> Vec<Value> {
    let at = |day: &str| format!("2026-{day}T00:00:00.000Z");
    vec![
        stored("unresolved", json!({ "created_at": at("10-02") })),
        stored("recorded", json!({ "created_at": at("10-03"), "won": true })),
        stored("missing", json!({ "created_at": at("10-04"), "matchId": "2" })),
        stored("before", json!({ "created_at": at("09-01") })),
    ]
}

#[tokio::test]
async fn backfill_only_writes_when_told_to() {
    for apply in [false, true] {
        let (tables, database) = database::start().await;
        tables.lock().unwrap().insert("matches", october());
        let (_, steam) = start_steam(0).await;
        let mut decisions = Vec::new();
        let run = backfill(&database, &steam, apply);
        let counts = run.run(|decision| decisions.push(decision["id"].clone())).await.unwrap();
        let expected = json!({ "checked": 3, "confirmed": 1, "not_found": 1, "resolved": 1 });
        assert_eq!(json!(counts), expected);
        assert_eq!(decisions, ["unresolved", "recorded", "missing"]);
        let tables = tables.lock().unwrap();
        assert_eq!(tables.writes.len(), if apply { 3 } else { 0 });
        let won = &tables.row("matches", "unresolved")["won"];
        assert_eq!(*won, if apply { json!(true) } else { Value::Null });
    }
}

#[tokio::test]
async fn backfill_reads_every_page() {
    let (tables, database) = database::start().await;
    let rows = (0..1205).map(|i| {
        let at = format!("2026-10-02T00:{:02}:{:02}.000Z", i / 60, i % 60);
        stored(&format!("row-{i:04}"), json!({ "created_at": at, "won": true }))
    });
    tables.lock().unwrap().insert("matches", rows);
    let (_, steam) = start_steam(0).await;
    let counts = backfill(&database, &steam, false).run(|_| {}).await.unwrap();
    assert_eq!(counts["confirmed"], 1205);
}

#[tokio::test]
async fn backfill_retries_and_then_gives_up() {
    let (tables, database) = database::start().await;
    tables.lock().unwrap().insert("matches", october().into_iter().take(1));
    let (_, steam) = start_steam(2).await;
    let counts = backfill(&database, &steam, false).run(|_| {}).await.unwrap();
    assert_eq!(counts["resolved"], 1);

    let (_, steam) = start_steam(100).await;
    let error = backfill(&database, &steam, false).run(|_| {}).await.unwrap_err();
    assert!(error.to_string().contains("Valve requests keep failing"));
}
