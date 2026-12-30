//! Against a real PostgreSQL. Set `POSTGRES_TEST_URL` to run them, such as to
//! `postgresql://postgres:postgres@localhost:5432/postgres`.

use serde_json::{json, Value};
use tokio_postgres::NoTls;

use super::*;

/// A new empty database, and a plain connection to it.
async fn fresh() -> Option<(Database, tokio_postgres::Client)> {
    let admin = std::env::var("POSTGRES_TEST_URL").ok()?;
    let name = format!("vision_test_{}", Uuid::new_v4().simple());
    connect(&admin).await.batch_execute(&format!("CREATE DATABASE {name}")).await.unwrap();
    let (server, _) = admin.rsplit_once('/').unwrap();
    let url = format!("{server}/{name}");
    Some((Database::new(&url), connect(&url).await))
}

async fn connect(url: &str) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(url, NoTls).await.unwrap();
    tokio::spawn(connection);
    client
}

fn clip<'a>(id: &'a str, match_id: &'a str) -> NewRequest<'a> {
    NewRequest {
        request_type: "clip",
        clip_id: Some(id),
        clip_url: Some("https://clips.twitch.tv/x"),
        stream_username: None,
        num_frames: 3,
        debug: false,
        force: false,
        include_image: true,
        match_id: Some(match_id),
        only_draft: false,
    }
}

async fn add(db: &Database, request: NewRequest<'_>) -> (QueueRow, bool) {
    let queued = db.add_to_queue(&request).await;
    (queued.row.expect("the database took the request"), queued.deduplicated)
}

fn places(row: &QueueRow) -> (Option<i32>, Option<i32>) {
    (row.position, row.estimated_wait_seconds)
}

#[tokio::test]
async fn migrates_an_empty_and_an_older_database() {
    let Some((db, plain)) = fresh().await else { return };
    plain
        .batch_execute(
            "CREATE TABLE processing_queue (
                id SERIAL PRIMARY KEY, request_id TEXT UNIQUE NOT NULL, clip_id TEXT,
                clip_url TEXT, stream_username TEXT, num_frames INTEGER DEFAULT 3,
                debug BOOLEAN DEFAULT FALSE, force BOOLEAN DEFAULT FALSE,
                include_image BOOLEAN DEFAULT TRUE, request_type TEXT NOT NULL,
                status TEXT NOT NULL, created_at TIMESTAMP NOT NULL, started_at TIMESTAMP,
                completed_at TIMESTAMP, position INTEGER, estimated_completion_time TIMESTAMP,
                estimated_wait_seconds INTEGER, result_id TEXT
            )",
        )
        .await
        .unwrap();
    for _ in 0..2 {
        assert!(db.migrate().await);
        assert!(db.initialize().await);
    }
    let applied = plain.query("SELECT name FROM migrations ORDER BY id", &[]).await.unwrap();
    let applied: Vec<String> = applied.iter().map(|row| row.get(0)).collect();
    assert_eq!(applied, ["001_initial_schema.sql", "002_add_match_id.sql"]);
    assert_eq!(add(&db, clip("a", "1")).await.0.status, "pending");
}

#[tokio::test]
async fn queues_each_clip_once_and_moves_the_queue_up() {
    let Some((db, _plain)) = fresh().await else { return };
    let (first, repeated) = add(&db, clip("a", "1")).await;
    assert_eq!((places(&first), repeated), ((Some(1), Some(15)), false));
    let (again, repeated) = add(&db, clip("a", "1")).await;
    assert_eq!((again.request_id, repeated), (first.request_id.clone(), true));
    // A draft of the same clip is a different request, and one per match is enough.
    let draft = |id| NewRequest { only_draft: true, ..clip(id, "1") };
    let (second, repeated) = add(&db, draft("a")).await;
    assert_eq!((places(&second), repeated), ((Some(2), Some(30)), false));
    assert_eq!(add(&db, draft("b")).await.0.request_id, second.request_id);
    let stream = || NewRequest {
        request_type: "stream",
        clip_id: None,
        clip_url: None,
        stream_username: Some("somebody"),
        match_id: None,
        ..clip("", "")
    };
    let (third, _) = add(&db, stream()).await;
    // Streams are estimated at 25 seconds.
    assert_eq!(places(&third), (Some(3), Some(75)));
    assert!(add(&db, stream()).await.1);

    let next = db.next_pending().await.unwrap();
    assert_eq!(next.request_id, first.request_id);
    assert!(db.update_status(&next.request_id, "processing", None, None).await);
    assert!(db.queue_row(&first.request_id).await.unwrap().started_at.is_some());
    assert!(db.update_status(&next.request_id, "completed", Some("a"), None).await);
    let done = db.queue_row(&first.request_id).await.unwrap();
    assert_eq!((done.status.as_str(), done.result_id.as_deref()), ("completed", Some("a")));
    assert_eq!(db.queue_row(&second.request_id).await.unwrap().position, Some(1));

    let (counts, recent) = db.queue_overview().await.unwrap();
    let mut counts = counts;
    counts.sort_unstable();
    assert_eq!(counts, [("completed".to_owned(), 1), ("pending".to_owned(), 2)]);
    assert_eq!(recent[0].request_id, third.request_id);
}

#[tokio::test]
async fn retries_a_failed_clip_six_times() {
    let Some((db, _plain)) = fresh().await else { return };
    let (row, _) = add(&db, clip("a", "1")).await;
    let id = row.request_id.as_str();
    for _ in 0..6 {
        assert!(db.update_status(id, "failed", None, Some("transient")).await);
        assert_eq!(db.recent_failed_clips().await, [id]);
        assert!(db.requeue_for_retry(id, 60.0).await);
        // It waits for its delay.
        assert!(db.next_pending().await.is_none());
    }
    assert!(!db.requeue_for_retry(id, 0.0).await);
    db.update_status(id, "failed", None, Some("transient")).await;
    assert!(db.recent_failed_clips().await.is_empty());

    let (other, _) = add(&db, clip("b", "2")).await;
    db.update_status(&other.request_id, "failed", None, Some("permanent")).await;
    assert!(db.recent_failed_clips().await.is_empty());
}

#[tokio::test]
async fn resets_requests_that_are_stuck() {
    let Some((db, _plain)) = fresh().await else { return };
    let (row, _) = add(&db, clip("a", "1")).await;
    db.update_status(&row.request_id, "processing", None, None).await;
    let minutes = |minutes| now().checked_add(SignedDuration::from_mins(minutes)).unwrap();
    assert!(db.reset_stuck(minutes(-2)).await.unwrap().is_empty());
    assert_eq!(db.reset_stuck(minutes(2)).await.unwrap(), std::slice::from_ref(&row.request_id));
    assert_eq!(db.queue_row(&row.request_id).await.unwrap().status, "failed");
}

#[tokio::test]
async fn knows_what_it_has_about_a_match() {
    let Some((db, _plain)) = fresh().await else { return };
    let status = |db_status: &str, clip_id: &str, request_id: Option<&str>| MatchStatus {
        status: db_status.to_owned(),
        clip_id: Some(clip_id.to_owned()),
        request_id: request_id.map(str::to_owned),
    };
    let save = |id: &'static str, result: Value| {
        let db = &db;
        async move { assert!(db.save_clip_result(id, "u", &result, Some(1.5), Some("7")).await) }
    };
    assert_eq!(db.match_status("7").await, None);
    save("d", json!({ "is_draft": true, "draft_player_order": ["One"], "captains": {} })).await;
    assert_eq!(db.match_status("7").await, Some(status("draft", "d", None)));
    let (row, _) = add(&db, clip("s", "7")).await;
    let pending = status("pending", "s", Some(&row.request_id));
    assert_eq!(db.match_status("7").await, Some(pending));
    db.update_status(&row.request_id, "failed", None, None).await;
    let failed = status("failed", "s", Some(&row.request_id));
    assert_eq!(db.match_status("7").await, Some(failed));
    // A result without heroes does not count.
    save("e", json!({ "heroes": [] })).await;
    assert_eq!(db.match_status("7").await.map(|found| found.status), Some("failed".to_owned()));

    let hero = |score: f64, extra: Value| {
        let mut hero = json!({ "team": "Radiant", "position": 0, "hero_id": 1,
            "hero_localized_name": "Axe", "match_score": score });
        hero.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        hero
    };
    save("s", json!({ "heroes": [hero(0.5, json!({ "player_name": "One", "rank": 3 }))] })).await;
    assert_eq!(db.match_status("7").await, Some(status("completed", "s", None)));
    let in_game = json!({ "detection_source": "in_game", "heroes": [hero(0.5, json!({}))] });
    save("g", in_game).await;
    let merged = db.match_result("7").await.unwrap();
    assert_eq!((merged["clip_id"].as_str(), merged["clip_url"].as_str()), (Some("g"), Some("u")));
    assert_eq!(merged["heroes"], json!([hero(0.5, json!({ "player_name": "One", "rank": 3 }))]));
    assert_eq!(
        merged["players"],
        json!([{ "position": 1, "team": "Radiant", "hero": "Axe", "hero_id": 1,
            "rank": 3, "player_name": "One" }])
    );
    assert_eq!(merged["draft_info"]["draft_player_order"], json!(["One"]));
    assert_eq!(db.clip_result("d").await.unwrap()["is_draft"], json!(true));
}

#[tokio::test]
async fn replaces_connections_that_the_server_closed() {
    let Some((db, plain)) = fresh().await else { return };
    add(&db, clip("a", "1")).await;
    let kill = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
        WHERE datname = current_database() AND pid <> pg_backend_pid()";
    plain.query(kill, &[]).await.unwrap();
    assert!(db.next_pending().await.is_some());
}

#[tokio::test]
async fn answers_without_a_database() {
    let db = Database::new("postgresql://postgres@127.0.0.1:1/nothing");
    assert!(!db.initialize().await);
    assert!(!db.migrate().await);
    assert!(db.clip_result("a").await.is_none());
    assert!(db.next_pending().await.is_none());
    let queued = db.add_to_queue(&clip("a", "1")).await;
    assert!(queued.row.is_none() && !queued.deduplicated);
    assert!(db.queue_overview().await.is_err());
    assert!(Database::new("not an address").next_pending().await.is_none());
}
