//! The two servers. `rust-twitch-events.test.ts` checks them with the JavaScript client.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use dotabod_common::socket_client::{Incoming, SocketClient};
use dotabod_twitch_events::{http, sockets};
use reqwest::{Client, Method};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

use crate::fake::{start, Service, BOT, CRITICAL};

async fn serve(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, app).await });
    address
}

async fn connect(service: &Service) -> (SocketClient, UnboundedReceiver<Incoming>) {
    let address = serve(sockets::router(Arc::clone(&service.events))).await;
    SocketClient::connect(&format!("ws://{address}"))
}

async fn next(incoming: &mut UnboundedReceiver<Incoming>) -> (String, Vec<Value>) {
    loop {
        let message = timeout(Duration::from_secs(5), incoming.recv()).await.unwrap().unwrap();
        if let Incoming::Event { name, args } = message {
            return (name, args);
        }
    }
}

#[tokio::test]
async fn answers_with_the_conduit() {
    let service = start(&[]).await;
    let (client, mut incoming) = connect(&service).await;
    client.emit("getConduitData", [json!({ "forceRefresh": false })]);
    let answer = ("conduitData".to_owned(), vec![json!({ "conduitId": "conduit" })]);
    assert_eq!(next(&mut incoming).await, answer);

    // Without a refresh it is remembered.
    service.world().conduits = json!([]);
    client.emit("getConduitData", []);
    assert_eq!(next(&mut incoming).await, answer);
    client.emit("getConduitData", [json!({ "forceRefresh": true })]);
    let error = json!({ "error": "Failed to fetch conduit ID" });
    assert_eq!(next(&mut incoming).await, ("conduitError".to_owned(), vec![error]));
}

#[tokio::test]
async fn subscribes_and_revokes_on_request() {
    let service = start(&["1", "2"]).await;
    let (client, _incoming) = connect(&service).await;
    client.emit("enable", [json!("1")]);
    service.until(|world| world.creates.len() == 11).await;
    client.emit("resubscribe", [json!("2")]);
    service.until(|world| world.creates.len() == 22).await;

    // Twitch reports each lost subscription, which must count once.
    for _ in 0..3 {
        client.emit("revoke", [json!("1")]);
    }
    service.until(|world| !world.written("disable_notifications").is_empty()).await;
    assert_eq!(service.world().deletes.len(), 11);
    assert_eq!(service.world().written("settings").len(), 1);
}

#[tokio::test]
async fn follows_whether_the_bot_is_banned() {
    let service = start(&[]).await;
    service.world().add_subscriptions(BOT, &CRITICAL);
    let (client, _incoming) = connect(&service).await;
    let twitch = service.events.twitch();
    assert!(!twitch.bot_is_banned().await);
    let becomes = async |banned: bool| {
        let change = async {
            while twitch.bot_is_banned().await != banned {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        timeout(Duration::from_secs(5), change).await.unwrap();
    };
    client.emit("revoke", [json!(BOT)]);
    becomes(true).await;
    client.emit("grant", [json!("1")]);
    client.emit("grant", [json!(BOT)]);
    becomes(false).await;
}

#[tokio::test]
async fn tells_the_monitor_whether_a_client_is_connected() {
    let service = start(&[]).await;
    let address = serve(http::router(Arc::clone(&service.events))).await;
    let web = Client::new();
    let get = async |path: &str| {
        let answer = web.get(format!("http://{address}{path}")).send().await.unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    };
    let body =
        |connected: bool| (200, format!(r#"{{"eventsConnected":{connected},"status":"ok"}}"#));
    assert_eq!(get("/webhook").await, body(false));
    let (client, mut incoming) = connect(&service).await;
    client.emit("getConduitData", []);
    next(&mut incoming).await;
    assert_eq!(get("/WEBHOOK/?probe=1").await, body(true));
    assert_eq!(get("/webhook/other").await, (404, String::new()));

    drop((client, incoming));
    timeout(Duration::from_secs(5), async { while get("/webhook").await != body(false) {} })
        .await
        .unwrap();

    let ask = async |method: Method| {
        web.request(method, format!("http://{address}/webhook")).send().await.unwrap()
    };
    let head = ask(Method::HEAD).await;
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers()["content-length"], body(false).1.len().to_string());
    assert_eq!(ask(Method::OPTIONS).await.headers()["allow"], "GET,HEAD");
    assert_eq!(ask(Method::POST).await.status(), 404);
}
