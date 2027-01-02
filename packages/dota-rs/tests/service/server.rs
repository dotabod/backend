//! Raw requests to the whole server, because the HTTP library also changes replies.

use std::sync::Arc;
use std::time::Duration;

use dotabod_dota::accounts::Who;
use dotabod_dota::error::Error;
use dotabod_dota::http::{Reply, Site};
use dotabod_dota::overlay_socket::{router, Client, Overlays, Service, Window};
use dotabod_dota::packet::Object;
use dotabod_dota::server::serve;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const IDLE_TIMEOUT: Duration = Duration::from_millis(200);

struct Fake;

impl Site for Fake {
    async fn packet(&self, _packet: Object) -> Reply {
        Reply { body: r#"{"status":"ok"}"#, hold: false }
    }

    async fn twitch_id(&self, _token: &str) -> Option<String> {
        None
    }

    fn resubscribe(&self, _twitch_id: &str) {}

    async fn tooltips(&self, _twitch_id: &str) -> Result<Option<Value>, Error> {
        Ok(None)
    }
}

impl Service for Fake {
    async fn find(&self, _who: Who<'_>) -> Option<Client> {
        None
    }

    fn overlay_seen(&self, _token: &str) {}

    async fn overlay_connected(&self, _token: &str) {}

    async fn win_loss(&self, _token: &str, _window: Window) -> Option<Value> {
        None
    }
}

async fn connect() -> TcpStream {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (_, overlays) = Overlays::new();
    let overlays = router(Arc::new(Fake), overlays);
    tokio::spawn(serve(listener, Arc::new(Fake), overlays, IDLE_TIMEOUT));
    TcpStream::connect(address).await.unwrap()
}

/// Returns the lines of the reply without its date, in order.
async fn send(request: &str) -> Vec<String> {
    let mut connection = connect().await;
    connection.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    connection.read_to_string(&mut reply).await.unwrap();
    let lines = reply.lines().filter(|line| !line.starts_with("date: "));
    let mut lines: Vec<_> = lines.map(str::to_owned).collect();
    lines[1..].sort();
    lines
}

#[tokio::test]
async fn answers_a_packet_on_the_wire() {
    let body = r#"{"auth":{"token":"a"}}"#;
    let request = format!(
        "POST / HTTP/1.1\r\nhost: a\r\nconnection: close\r\ncontent-type: application/json\r\n\
        content-length: {}\r\n\r\n{body}",
        body.len()
    );
    let expected = [
        "HTTP/1.1 200 OK",
        "",
        "connection: close",
        "content-length: 15",
        "content-type: application/json; charset=utf-8",
        "vary: Origin",
        r#"{"status":"ok"}"#,
    ];
    assert_eq!(send(&request).await, expected);
}

#[tokio::test]
async fn adds_no_length_to_an_unchanged_reply() {
    let tag = r#"W/"f-VaSQ4oDUiZblZNAEkkN+sX+q3Sg""#;
    let request =
        format!("GET / HTTP/1.1\r\nhost: a\r\nconnection: close\r\nif-none-match: {tag}\r\n\r\n");
    let etag = format!("etag: {tag}");
    let expected = ["HTTP/1.1 304 Not Modified", "", "connection: close", &etag, "vary: Origin"];
    assert_eq!(send(&request).await, expected);
}

#[tokio::test]
async fn keeps_a_connection_open_between_packets() {
    let mut connection = connect().await;
    for _ in 0..3 {
        let request = "POST / HTTP/1.1\r\nhost: a\r\ncontent-length: 2\r\n\r\n{}";
        connection.write_all(request.as_bytes()).await.unwrap();
        let mut reply = [0; 1024];
        let length = connection.read(&mut reply).await.unwrap();
        assert!(reply[..length].starts_with(b"HTTP/1.1 200 OK"));
    }
}

#[tokio::test]
async fn serves_overlays_on_the_same_port() {
    let request = "GET /socket.io/?EIO=4&transport=polling HTTP/1.1\r\nhost: a\r\n\
        origin: https://dotabod.com\r\nconnection: close\r\n\r\n";
    let reply = send(request).await;
    assert_eq!(reply[0], "HTTP/1.1 200 OK");
    assert!(reply.contains(&"access-control-allow-origin: https://dotabod.com".to_owned()));
    assert!(reply.iter().any(|line| line.contains(r#""pingInterval":15000,"pingTimeout":60000"#)));
}

#[tokio::test]
async fn closes_a_connection_without_requests() {
    let mut connection = connect().await;
    let mut rest = Vec::new();
    let closed = tokio::time::timeout(IDLE_TIMEOUT * 10, connection.read_to_end(&mut rest)).await;
    assert!(closed.expect("the server to hang up").is_ok());
}
