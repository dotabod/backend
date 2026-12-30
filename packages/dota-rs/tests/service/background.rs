use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use axum::Router;
use dotabod_dota::blocked_tokens::BlockedTokens;
use dotabod_dota::patches::PatchChecker;
use dotabod_dota::setup_signals::SetupSignals;
use dotabod_dota::{scheduled, unresolved};
use jiff::SignedDuration;
use serde_json::{json, Value};
use tokio::time::{pause, resume, sleep, timeout};

use crate::database::{self, Shared};
use crate::redis::FakeRedis;

const PREFIX: &str = "dotabod:invalid_token:";

async fn eventually(what: &str, check: impl Fn() -> bool) {
    let waiting = async {
        while !check() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(5), waiting).await.expect(what);
}

#[tokio::test]
async fn blocked_tokens_are_kept_in_redis_until_unblocked() {
    let (redis, store) = FakeRedis::start().await;
    let blocked = BlockedTokens::new(store);
    let stored = |token: &str| redis.data.lock().unwrap().contains_key(&format!("{PREFIX}{token}"));
    blocked.block("banned");
    blocked.block_briefly("unlucky");
    eventually("the block to be stored", || stored("banned")).await;
    assert!(blocked.contains("banned") && blocked.contains("unlucky") && blocked.contains(""));
    assert!(!stored("unlucky"), "a failed lookup is no proof");
    blocked.unblock("banned");
    assert!(!blocked.contains("banned"));
    eventually("the block to be removed", || !stored("banned")).await;
}

#[tokio::test]
async fn blocks_end_by_themselves() {
    let (_redis, store) = FakeRedis::start().await;
    let blocked = BlockedTokens::new(store);
    pause();
    blocked.block("banned");
    blocked.block_briefly("unlucky");
    tokio::time::advance(Duration::from_secs(5 * 60)).await;
    assert!(blocked.contains("banned") && !blocked.contains("unlucky"));
    tokio::time::advance(Duration::from_secs(24 * 60 * 60)).await;
    assert!(!blocked.contains("banned"));
    resume();
}

#[tokio::test]
async fn loads_blocked_tokens_at_startup() {
    let (redis, store) = FakeRedis::start().await;
    let (tables, database) = database::start().await;
    for key in ["known", "tw-1", ""] {
        redis.data.lock().unwrap().insert(format!("{PREFIX}{key}"), "old".to_owned());
    }
    let account = |provider: &str, twitch: Value, user: Value| {
        json!({
            "provider": provider, "providerAccountId": twitch, "requires_refresh": true,
            "userId": user
        })
    };
    tables.lock().unwrap().insert(
        "accounts",
        [
            account("twitch", json!("tw-1"), json!("user-1")),
            account("twitch", Value::Null, json!("")),
            account("other", json!("tw-2"), json!("user-2")),
        ],
    );
    let blocked = BlockedTokens::new(store);
    blocked.load(&database).await;
    assert!(["known", "tw-1", "user-1"].iter().all(|token| blocked.contains(token)));
    assert!(!blocked.contains("tw-2"));
    let stored = |token: &str| redis.data.lock().unwrap().get(&format!("{PREFIX}{token}")).cloned();
    eventually("the new block to be stored", || stored("user-1").is_some()).await;
    // Writing a known one again would extend it on every restart.
    assert_eq!(stored("tw-1").as_deref(), Some("old"));
}

/// The keys written, one list per request.
fn written(tables: &Shared) -> Vec<Vec<String>> {
    let tables = tables.lock().unwrap();
    let key = |row: &Value| {
        format!("{} {}", row["key"].as_str().unwrap(), row["userId"].as_str().unwrap())
    };
    let rows = |body: &Value| match body.as_array() {
        Some(rows) => rows.iter().map(key).collect(),
        None => vec![key(body)],
    };
    tables.writes.iter().map(|(_, _, _, body)| rows(body)).collect()
}

#[tokio::test]
async fn setup_signals_are_batched_after_the_first() {
    let (tables, database) = database::start().await;
    let signals = SetupSignals::new(database);
    for _ in 0..3 {
        signals.gsi_seen("a");
        signals.overlay_seen("b");
    }
    eventually("the first signals", || written(&tables).len() == 2).await;
    let mut first = written(&tables);
    first.sort();
    assert_eq!(first, [["gsi_first_seen_at a"], ["overlay_first_seen_at b"]]);
    eventually("the batch", || written(&tables).len() == 3).await;
    assert_eq!(written(&tables)[2], ["gsi_last_seen_at a", "overlay_socket_last_seen_at b"]);
    let tables = tables.lock().unwrap();
    assert!(tables.writes[0].2.contains("ignore-duplicates"));
    assert!(tables.writes[2].2.contains("merge-duplicates"));
}

#[tokio::test]
async fn a_full_batch_does_not_wait() {
    let (tables, database) = database::start().await;
    let signals = SetupSignals::new(database);
    for user in 0..50 {
        signals.gsi_seen(&format!("user-{user}"));
    }
    eventually("the batch", || written(&tables).iter().any(|keys| keys.len() == 50)).await;
    sleep(Duration::from_millis(1100)).await;
    assert_eq!(written(&tables).len(), 51);
}

#[tokio::test]
async fn one_bad_row_does_not_lose_the_others() {
    for (failure, expected) in
        [((409, r#"{"code":"23503","message":"no user"}"#), 5), ((503, ""), 3)]
    {
        let (tables, database) = database::start().await;
        let signals = SetupSignals::new(Arc::clone(&database));
        signals.gsi_seen("a");
        signals.gsi_seen("b");
        eventually("the first signals", || written(&tables).len() == 2).await;
        tables.lock().unwrap().failures.push(failure);
        sleep(Duration::from_millis(1300)).await;
        assert_eq!(written(&tables).len(), expected);
    }
}

#[tokio::test]
async fn announces_a_patch_published_since_the_last_check() {
    let now = jiff::Timestamp::now().as_second();
    let list = |patches: Value| (200, json!({ "patches": patches }).to_string());
    let patch = |name: &str, at: i64| json!({ "patch_name": name, "patch_timestamp": at });
    let answers = Arc::new(Mutex::new(VecDeque::from([
        list(json!([patch("7.40", 1), patch("7.41", now - 900)])),
        list(json!([patch("7.41", now - 900)])),
        // Added late, so it is no news.
        list(json!([patch("7.41a", now - 600)])),
        (503, String::new()),
        list(json!([])),
        list(json!([patch("7.41", now - 900), patch("7.41b", now + 60)])),
        list(json!([patch("7.41b", now + 60)])),
    ])));
    let app = Router::new().fallback(move || async move {
        let (status, body) = answers.lock().unwrap().pop_front().unwrap();
        (StatusCode::from_u16(status).unwrap(), body)
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let mut checker = PatchChecker::new(reqwest::Client::new(), Some(url));
    let mut news = Vec::new();
    for _ in 0..7 {
        news.push(checker.check().await);
    }
    let expected = [None, None, None, None, None, Some("7.41b".to_owned()), None];
    assert_eq!(news, expected);
}

#[tokio::test]
async fn delivers_scheduled_messages_once() {
    let (tables, database) = database::start().await;
    let message = |id: &str, user: Value, at: &str| {
        json!({
            "id": id, "isForAllUsers": user.is_null(), "message": format!("{id} for {{username}}"),
            "sendAt": at, "status": "PENDING", "userId": user
        })
    };
    let past = "2026-01-01T00:00:00.000Z";
    {
        let mut tables = tables.lock().unwrap();
        tables.insert(
            "ScheduledMessage",
            [
                message("own", json!("a"), past),
                message("other", json!("b"), past),
                message("later", json!("a"), "2999-01-01T00:00:00.000Z"),
                message("global", Value::Null, past),
            ],
        );
        tables.insert("users", [json!({ "id": "a" }), json!({ "id": "b" })]);
    }
    let said = Mutex::new(Vec::new());
    let deliver = |token: &'static str, name: &'static str| {
        let (database, said) = (&database, &said);
        async move {
            let say = |text: &str| said.lock().unwrap().push(text.to_owned());
            scheduled::deliver(database, token, name, say).await;
        }
    };
    let status = |id: &str| tables.lock().unwrap().row("ScheduledMessage", id)["status"].clone();
    deliver("a", "Anna").await;
    deliver("a", "Anna").await;
    assert_eq!(*said.lock().unwrap(), ["own for Anna", "global for Anna"]);
    assert_eq!((status("own"), status("global")), (json!("DELIVERED"), json!("PENDING")));
    deliver("b", "Ben").await;
    assert_eq!(said.lock().unwrap()[2..], ["other for Ben", "global for Ben"]);
    assert_eq!((status("global"), status("later")), (json!("DELIVERED"), json!("PENDING")));
}

#[tokio::test]
async fn reminds_of_each_unresolved_match_once() {
    let (_redis, store) = FakeRedis::start().await;
    let (tables, database) = database::start().await;
    let now = jiff::Timestamp::now();
    let ago = |minutes| dotabod_common::time::iso(now - SignedDuration::from_mins(minutes));
    let row = |id: &str, minutes, won: Value| {
        json!({
            "created_at": ago(minutes + 40), "id": id, "matchId": id, "updated_at": ago(minutes),
            "userId": "a", "won": won
        })
    };
    tables.lock().unwrap().insert(
        "matches",
        [
            row("due", 11, Value::Null),
            row("recent", 9, Value::Null),
            row("current", 11, Value::Null),
            row("won", 11, json!(true)),
            row("last-stream", 700, Value::Null),
        ],
    );
    let since = now - SignedDuration::from_hours(12);
    for expected in [vec!["due"], vec![]] {
        let matches = unresolved::load(&database, "a", "current", since).await.unwrap();
        assert_eq!(matches.len(), 2);
        let due = unresolved::due(&store, "a", matches, now).await.unwrap();
        let ids: Vec<_> = due.iter().map(|unresolved| unresolved.match_id.as_str()).collect();
        assert_eq!(ids, expected);
        unresolved::mark_reminded(&store, "a", "due").await.unwrap();
    }
}
