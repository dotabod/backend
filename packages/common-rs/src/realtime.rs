//! Live database changes from Supabase Realtime, which speaks the Phoenix channel protocol.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::{interval, sleep, timeout};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

use crate::{log, Object};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT: Duration = Duration::from_secs(25);
const RETRY_AT_MOST: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Insert,
    Update,
    Delete,
}

#[derive(Debug, PartialEq)]
pub struct Change {
    pub kind: Kind,
    pub table: String,
    /// Empty for a deleted row.
    pub new: Object,
    /// Only the columns that the table's replica identity includes.
    pub old: Object,
}

/// What to listen to: an event (`INSERT`, `UPDATE`, `DELETE` or `*`) and a table.
pub type Subscription<'a> = (&'a str, &'a str);

pub struct Realtime {
    address: String,
    join: String,
    topic: String,
}

impl Realtime {
    pub fn new(url: &str, secret: &str, name: &str, subscriptions: &[Subscription<'_>]) -> Self {
        let host = url.trim_end_matches('/').replacen("http", "ws", 1);
        let topic = format!("realtime:{name}");
        let changes: Vec<_> = subscriptions
            .iter()
            .map(|(event, table)| json!({ "event": event, "schema": "public", "table": table }))
            .collect();
        let join = json!({
            "event": "phx_join",
            "join_ref": "1",
            "payload": {
                "access_token": secret,
                "config": {
                    "broadcast": { "ack": false, "self": false },
                    "postgres_changes": changes,
                    "presence": { "enabled": false, "key": "" },
                    "private": false
                }
            },
            "ref": "1",
            "topic": topic
        });
        Self {
            address: format!("{host}/realtime/v1/websocket?apikey={secret}&vsn=1.0.0"),
            join: join.to_string(),
            topic,
        }
    }

    /// Runs until the receiver is dropped. Changes made while disconnected are not repeated.
    pub fn listen(self) -> mpsc::UnboundedReceiver<Change> {
        let (changes, receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut failures = 0;
            while !changes.is_closed() {
                let mut joined = false;
                let result = self.session(&changes, &mut joined).await;
                failures = if joined { 1 } else { failures + 1 };
                // The address holds the secret, and socket errors do not include it.
                let error = result.err().map(|lost| lost.to_string());
                self.log_status(json!({ "err": error, "status": "CHANNEL_ERROR" }));
                sleep((Duration::from_secs(1) * failures).min(RETRY_AT_MOST)).await;
            }
        });
        receiver
    }

    fn log_status(&self, fields: Value) {
        let name = self.topic.trim_start_matches("realtime:").trim_start_matches("dev-");
        log::info(&format!("[SUPABASE] Subscription status on {name}:"), fields);
    }

    async fn session(
        &self,
        changes: &mpsc::UnboundedSender<Change>,
        joined: &mut bool,
    ) -> Result<(), Lost> {
        let connecting = timeout(CONNECT_TIMEOUT, connect_async(&self.address)).await;
        let (mut socket, _) = connecting.map_err(|_| Lost::Silent)??;
        socket.send(Message::text(self.join.as_str())).await?;
        let mut heartbeat = interval(HEARTBEAT);
        // The first tick is immediate, and joining already shows that the server answers.
        heartbeat.tick().await;
        let mut answered = true;
        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    if !std::mem::take(&mut answered) {
                        return Err(Lost::Silent);
                    }
                    let beat = json!({
                        "event": "heartbeat", "payload": {}, "ref": "0", "topic": "phoenix"
                    });
                    socket.send(Message::text(beat.to_string())).await?;
                }
                message = socket.next() => {
                    let message = message.ok_or(Lost::Closed)??;
                    answered = true;
                    let Message::Text(text) = message else { continue };
                    let Ok(message) = serde_json::from_str::<Value>(&text) else { continue };
                    if message["topic"] != self.topic.as_str() {
                        continue;
                    }
                    match message["event"].as_str() {
                        Some("phx_reply") if message["payload"]["status"] == "ok" => {
                            *joined = true;
                            self.log_status(json!({ "status": "SUBSCRIBED" }));
                        }
                        Some("phx_reply" | "phx_error" | "phx_close") => {
                            return Err(Lost::Refused);
                        }
                        Some("system") if message["payload"]["status"] == "error" => {
                            return Err(Lost::Refused);
                        }
                        Some("postgres_changes") => {
                            let change = read_change(&message["payload"]["data"]);
                            if change.is_some_and(|change| changes.send(change).is_err()) {
                                return Err(Lost::Closed);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

enum Lost {
    Closed,
    Refused,
    Silent,
    Socket(Box<SocketError>),
}

impl From<SocketError> for Lost {
    fn from(error: SocketError) -> Self {
        Self::Socket(Box::new(error))
    }
}

impl std::fmt::Display for Lost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => formatter.write_str("closed"),
            Self::Refused => formatter.write_str("the server refused the subscription"),
            Self::Silent => formatter.write_str("the server did not answer"),
            Self::Socket(error) => error.fmt(formatter),
        }
    }
}

fn read_change(data: &Value) -> Option<Change> {
    let kind = match data["type"].as_str()? {
        "INSERT" => Kind::Insert,
        "UPDATE" => Kind::Update,
        "DELETE" => Kind::Delete,
        _ => return None,
    };
    let row = |key: &str| data[key].as_object().cloned().unwrap_or_default();
    let table = data["table"].as_str()?.to_owned();
    Some(Change { kind, table, new: row("record"), old: row("old_record") })
}
