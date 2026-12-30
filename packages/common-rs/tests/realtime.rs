//! Runs the real client against a small server that speaks the Phoenix protocol.

use std::time::Duration;

use dotabod_common::realtime::{Kind, Realtime};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_async, WebSocketStream};

async fn join(listener: &TcpListener, status: &str) -> (WebSocketStream<TcpStream>, Value) {
    let (stream, _) = listener.accept().await.unwrap();
    let mut socket = accept_async(stream).await.unwrap();
    let request = socket.next().await.unwrap().unwrap();
    let request = serde_json::from_str(request.to_text().unwrap()).unwrap();
    send(&mut socket, "phx_reply", json!({ "response": {}, "status": status })).await;
    (socket, request)
}

async fn send(socket: &mut WebSocketStream<TcpStream>, event: &str, payload: Value) {
    let message = json!({ "event": event, "payload": payload, "topic": "realtime:dota" });
    socket.send(Message::text(message.to_string())).await.unwrap();
}

fn update(locale: &str) -> Value {
    json!({ "data": {
        "old_record": { "id": "a" }, "record": { "id": "a", "locale": locale },
        "table": "users", "type": "UPDATE"
    }, "ids": [1] })
}

#[tokio::test]
async fn delivers_changes_and_rejoins_after_a_drop() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let subscriptions = [("UPDATE", "users"), ("*", "settings")];
    let mut changes = Realtime::new(&url, "secret", "dota", &subscriptions).listen();

    let (mut socket, request) = join(&listener, "ok").await;
    assert_eq!(
        (&request["event"], &request["topic"]),
        (&json!("phx_join"), &json!("realtime:dota"))
    );
    assert_eq!(request["payload"]["access_token"], "secret");
    assert_eq!(
        request["payload"]["config"]["postgres_changes"],
        json!([
            { "event": "UPDATE", "schema": "public", "table": "users" },
            { "event": "*", "schema": "public", "table": "settings" }
        ])
    );
    send(&mut socket, "presence_state", json!({})).await;
    send(&mut socket, "postgres_changes", update("en")).await;
    let change = changes.recv().await.unwrap();
    assert_eq!((change.kind, change.table.as_str()), (Kind::Update, "users"));
    assert_eq!((&change.new["locale"], &change.old["id"]), (&json!("en"), &json!("a")));
    drop(socket);

    let limit = Duration::from_secs(5);
    let (mut socket, _) = timeout(limit, join(&listener, "ok")).await.unwrap();
    send(&mut socket, "postgres_changes", update("de")).await;
    assert_eq!(changes.recv().await.unwrap().new["locale"], "de");
}

#[tokio::test]
async fn retries_when_the_subscription_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let _changes = Realtime::new(&url, "secret", "dota", &[("*", "users")]).listen();
    join(&listener, "error").await;
    timeout(Duration::from_secs(5), join(&listener, "ok")).await.unwrap();
}
