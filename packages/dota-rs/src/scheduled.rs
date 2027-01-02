//! Announcements that wait until a streamer goes live. Port of `handle-scheduled-messages.ts`.

use dotabod_common::database::{Database, Error};
use dotabod_common::{log, time};
use jiff::Timestamp;
use serde_json::{json, Value};

/// Sends the messages that are due and were not delivered to this streamer yet.
pub async fn deliver(database: &Database, token: &str, name: &str, say: impl Fn(&str)) {
    let messages = match load(database, token).await {
        Ok(messages) => messages,
        Err(error) => {
            let error = error.to_string();
            log::error("Error fetching scheduled messages:", json!({ "error": error }));
            return;
        }
    };
    for message in &messages {
        // One failure must not keep the others back.
        if let Err(error) = deliver_one(database, token, name, message, &say).await {
            let error = error.to_string();
            log::error("Error handling scheduled messages:", json!({ "error": error }));
        }
    }
}

async fn load(database: &Database, token: &str) -> Result<Vec<Value>, Error> {
    let user = format!("eq.{token}");
    let now = format!("lte.{}", time::iso(Timestamp::now()));
    let due = [("select", "*"), ("sendAt", now.as_str()), ("status", "eq.PENDING")];
    let own = [&due[..], &[("userId", user.as_str())]].concat();
    let global = [&due[..], &[("isForAllUsers", "eq.true")]].concat();
    let mut messages = database.select("ScheduledMessage", &own).await?;
    messages.extend(database.select("ScheduledMessage", &global).await?);
    Ok(messages)
}

async fn deliver_one(
    database: &Database,
    token: &str,
    name: &str,
    message: &Value,
    say: &impl Fn(&str),
) -> Result<(), Error> {
    let id = message["id"].as_str().unwrap_or_default();
    let (message_is, user_is) = (format!("eq.{id}"), format!("eq.{token}"));
    let delivery =
        [("select", "id"), ("scheduledMessageId", message_is.as_str()), ("userId", &user_is)];
    if !database.select("MessageDelivery", &delivery).await?.is_empty() {
        return Ok(());
    }
    let text = message["message"].as_str().unwrap_or_default().replace("{username}", name);
    say(&text);
    log::info(&format!("Sent scheduled message to {name}: {text}"), json!({}));

    let now = time::iso(Timestamp::now());
    let row = json!({
        "createdAt": now, "deliveredAt": now, "scheduledMessageId": id, "status": "DELIVERED",
        "updatedAt": now, "userId": token
    });
    database.insert("MessageDelivery", &row).await?;
    if message["isForAllUsers"] == true {
        let users = database.count("users", &[("select", "id")]).await?;
        let delivered = [
            ("select", "id"),
            ("scheduledMessageId", message_is.as_str()),
            ("status", "eq.DELIVERED"),
        ];
        let delivered = database.count("MessageDelivery", &delivered).await?;
        if users == 0 || delivered < users {
            return Ok(());
        }
    }
    let changes = json!({ "status": "DELIVERED", "updatedAt": time::iso(Timestamp::now()) });
    let query = [("id", message_is.as_str()), ("select", "id")];
    database.update("ScheduledMessage", &query, &changes).await.map(drop)
}
