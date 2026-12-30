//! Checks what ends up in the database when something is turned off or on.

use std::sync::{Arc, Mutex};

use axum::body::to_bytes;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::Router;
use dotabod_common::database::Database;
use dotabod_common::disable::{disable, disable_setting, enable, notify, Reason};
use dotabod_common::health;
use serde_json::{json, Value};
use tokio::net::TcpListener;

type Sent = Arc<Mutex<Vec<(String, Value)>>>;

/// Refuses writes to the table `broken`.
async fn start(broken: &'static str) -> (Database, Sent) {
    let sent = Sent::default();
    let record = Arc::clone(&sent);
    let app = Router::new().fallback(move |request: Request| async move {
        let line = format!("{} {}", request.method(), request.uri());
        let body = to_bytes(request.into_body(), 10_000).await.unwrap();
        let mut body: Value = serde_json::from_slice(&body).unwrap_or_default();
        if let Some(row) = body.as_object_mut() {
            // Only that there is a time matters.
            for (_, at) in row.iter_mut().filter(|(key, at)| key.ends_with("_at") && at.is_string())
            {
                *at = "now".into();
            }
        }
        let status = if !broken.is_empty() && line.contains(broken) { 500 } else { 200 };
        record.lock().unwrap().push((line, body));
        (StatusCode::from_u16(status).unwrap(), "[]")
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (Database::new(&url, "secret").unwrap(), sent)
}

fn take(sent: &Sent) -> Vec<(String, Value)> {
    std::mem::take(&mut sent.lock().unwrap())
}

#[tokio::test]
async fn turns_the_bot_off_and_notes_why() {
    let (database, sent) = start("").await;
    let metadata = json!({ "disabled_by": "mod" });
    disable(&database, "user", Reason::ManualDisable, metadata.clone()).await.unwrap();
    disable_setting(&database, "user", "bets", Reason::ApiError, json!({})).await.unwrap();
    let sent = take(&sent);
    assert_eq!(
        sent[0],
        (
            "POST /rest/v1/settings?on_conflict=userId%2Ckey".to_owned(),
            json!({
                "auto_disabled_at": "now",
                "auto_disabled_by": "system",
                "disable_metadata": metadata,
                "disable_reason": "MANUAL_DISABLE",
                "key": "commandDisable",
                "updated_at": "now",
                "userId": "user",
                "value": true
            })
        )
    );
    assert_eq!(
        sent[1],
        (
            "POST /rest/v1/disable_notifications".to_owned(),
            json!({
                "created_at": "now",
                "metadata": metadata,
                "reason": "MANUAL_DISABLE",
                "setting_key": "commandDisable",
                "user_id": "user"
            })
        )
    );
    assert_eq!((&sent[2].1["key"], &sent[2].1["value"]), (&json!("bets"), &json!(false)));
}

#[tokio::test]
async fn a_failed_write_leaves_no_notification() {
    let (database, sent) = start("settings").await;
    assert!(disable(&database, "user", Reason::BotBanned, json!({})).await.is_err());
    assert_eq!(take(&sent).len(), 1);

    let (database, _) = start("disable_notifications").await;
    disable(&database, "user", Reason::BotBanned, json!({})).await.unwrap();
}

#[tokio::test]
async fn turns_the_bot_on_and_resolves_open_notifications() {
    let (database, sent) = start("").await;
    enable(&database, "user", None, false).await;
    enable(&database, "user", Some(Reason::TokenRevoked), true).await;
    let sent = take(&sent);
    assert_eq!(
        sent[0],
        (
            "PATCH /rest/v1/settings?userId=eq.user&key=eq.commandDisable".to_owned(),
            json!({
                "auto_disabled_at": null,
                "auto_disabled_by": null,
                "disable_metadata": null,
                "disable_reason": null,
                "updated_at": "now",
                "value": false
            })
        )
    );
    let open = "PATCH /rest/v1/disable_notifications?user_id=eq.user\
        &setting_key=eq.commandDisable&resolved_at=is.null";
    let resolved = |automatic: bool| json!({ "auto_resolved": automatic, "resolved_at": "now" });
    assert_eq!(sent[1], (open.to_owned(), resolved(false)));
    assert_eq!(sent[3], (format!("{open}&reason=eq.TOKEN_REVOKED"), resolved(true)));
}

#[tokio::test]
async fn a_notification_leaves_the_setting_alone() {
    let (database, sent) = start("").await;
    notify(&database, "user", Reason::AccountSharing, json!({ "steam": 1 })).await;
    let sent = take(&sent);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["reason"], "ACCOUNT_SHARING");
}

#[tokio::test]
async fn tells_whether_the_database_can_be_reached() {
    let (database, sent) = start("").await;
    assert!(health::database(&database).await.up);
    assert_eq!(take(&sent)[0].0, "GET /rest/v1/users?select=id&limit=1");

    let (database, _) = start("users").await;
    let status = health::database(&database).await;
    assert!(!status.up);
    assert!(status.message.contains("500"));
}
