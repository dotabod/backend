//! Runs the real client against a small server that records what it was sent.

use std::sync::{Arc, Mutex};

use axum::body::to_bytes;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::Router;
use dotabod_dota::accounts::{load, Who};
use dotabod_dota::database::Database;
use serde_json::{json, Value};

type Sent = Arc<Mutex<Vec<String>>>;

/// Gives the same answer to every request.
async fn serve(status: u16, answer: &'static str) -> (Database, Sent) {
    let sent = Sent::default();
    let record = Arc::clone(&sent);
    let app = Router::new().fallback(move |request: Request| async move {
        let line = {
            let header = |name| request.headers().get(name).map_or("", |v| v.to_str().unwrap());
            assert_eq!((header("apikey"), header("authorization")), ("secret", "Bearer secret"));
            format!("{} {} {}", request.method(), request.uri(), header("prefer"))
        };
        let body = to_bytes(request.into_body(), 10_000).await.unwrap();
        record.lock().unwrap().push(format!("{line} {}", String::from_utf8_lossy(&body)));
        (StatusCode::from_u16(status).unwrap(), answer)
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (Database::new(&url, "secret").unwrap(), sent)
}

#[tokio::test]
async fn sends_what_the_api_expects() {
    let (database, sent) = serve(200, r#"[{"id":1}]"#).await;
    let one = [("id", "eq.1")];
    assert_eq!(database.select("matches", &one).await.unwrap(), [json!({ "id": 1 })]);
    assert_eq!(database.update("matches", &one, &json!({ "won": true })).await.unwrap().len(), 1);
    database.insert("matches", &json!({ "id": 2 })).await.unwrap();
    database.upsert("settings", "userId,key", &json!([])).await.unwrap();
    assert!(database.insert_once("settings", "userId,key", &json!({})).await.unwrap());
    database.call("get_grouped_bets", &json!({ "channel_id": "7" })).await.unwrap();
    assert_eq!(
        *sent.lock().unwrap(),
        [
            "GET /rest/v1/matches?id=eq.1  ",
            r#"PATCH /rest/v1/matches?id=eq.1 return=representation {"won":true}"#,
            r#"POST /rest/v1/matches return=minimal {"id":2}"#,
            "POST /rest/v1/settings?on_conflict=userId%2Ckey resolution=merge-duplicates,return=minimal []",
            "POST /rest/v1/settings?on_conflict=userId%2Ckey resolution=ignore-duplicates,return=representation {}",
            r#"POST /rest/v1/rpc/get_grouped_bets  {"channel_id":"7"}"#,
        ]
    );
}

#[tokio::test]
async fn never_updates_a_whole_table() {
    let (database, sent) = serve(200, "[]").await;
    assert!(database.update("matches", &[], &json!({ "won": true })).await.is_err());
    assert!(sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reports_the_code_but_not_the_row() {
    let (database, _) =
        serve(409, r#"{"code":"23505","message":"duplicate","details":"private"}"#).await;
    let error = database.insert("matches", &Value::Null).await.unwrap_err();
    assert_eq!(error.to_string(), "23505: duplicate");

    let (database, _) = serve(502, "<html>").await;
    let error = database.select("matches", &[]).await.unwrap_err();
    assert_eq!(error.to_string(), "no code: 502 Bad Gateway");
}

#[tokio::test]
async fn hides_the_token_when_the_database_is_unreachable() {
    let database = Database::new("http://127.0.0.1:1", "secret").unwrap();
    let error = load(&database, Who::Token("private-token")).await.unwrap_err();
    assert!(!format!("{error} {error:?}").contains("private-token"));
}

#[tokio::test]
async fn tells_a_missing_user_from_a_failed_lookup() {
    let (database, sent) = serve(200, "[]").await;
    assert!(load(&database, Who::Token("a")).await.unwrap().is_none());
    assert!(load(&database, Who::TwitchId("7")).await.unwrap().is_none());
    assert!(sent.lock().unwrap()[1].contains("providerAccountId=eq.7"));

    let (database, _) = serve(503, "{}").await;
    assert!(load(&database, Who::Token("a")).await.is_err());
}
