//! Runs the real client against a small server that records what it was sent.

use std::sync::{Arc, Mutex};

use axum::body::to_bytes;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::Router;
use dotabod_common::database::Database;
use dotabod_dota::accounts::{load, Who};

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
