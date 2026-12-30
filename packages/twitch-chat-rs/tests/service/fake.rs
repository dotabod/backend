//! Twitch, the database and the Twitch events service.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Router;
use dotabod_common::database::Database;
use dotabod_common::socket_client::{Incoming, SocketClient};
use dotabod_common::twitch::{Config, Twitch};
use dotabod_twitch_chat::{Chat, Service, Settings};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use socketioxide::extract::{Data, SocketRef};
use socketioxide::SocketIo;
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::handshake::server as handshake;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_hdr_async, WebSocketStream};

pub const BOT: &str = "999";
/// Waits take a twentieth of the time.
pub const SPEED: u32 = 20;
const PATIENCE: Duration = Duration::from_secs(10);

pub struct Answer {
    pub status: u16,
    pub body: String,
    /// The answer waits until the other end is used or dropped.
    pub gate: Option<oneshot::Receiver<()>>,
}

pub fn sent() -> Answer {
    let body = json!({ "data": [{ "is_sent": true, "message_id": "id" }] }).to_string();
    Answer { status: 200, body, gate: None }
}

pub fn dropped(code: &str) -> Answer {
    let reason = json!({ "code": code, "message": "private" });
    let delivery = json!({ "drop_reason": reason, "is_sent": false, "message_id": "" });
    Answer { status: 200, body: json!({ "data": [delivery] }).to_string(), gate: None }
}

#[derive(Default)]
pub struct World {
    pub bot_needs_refresh: bool,
    /// How many of the next writes to the database fail.
    pub failing_writes: usize,
    /// `METHOD table filter` and content of every write.
    pub writes: Vec<(String, Value)>,

    /// The next answers to chat messages. Without one, the message is sent.
    pub answers: VecDeque<Answer>,
    pub messages: Vec<Value>,
    pub whispers: Vec<(String, Value)>,
    /// How many of the next shard updates Twitch accepts, but with an error.
    pub shard_errors: usize,
    /// Conduit and session of every shard update.
    pub shards: Vec<(String, String)>,

    /// How many of the next requests for the conduit get no answer.
    pub ignored_conduit_requests: usize,
    /// Whether each request for the conduit asked for a fresh one.
    pub conduit_requests: Vec<bool>,
    /// What was sent to the Twitch events service.
    pub told: Vec<(&'static str, String)>,
}

impl World {
    pub fn texts(&self) -> Vec<&str> {
        self.messages.iter().filter_map(|message| message["message"].as_str()).collect()
    }

    pub fn written(&self, start: &str) -> Vec<&Value> {
        self.writes.iter().filter(|(to, _)| to.starts_with(start)).map(|(_, row)| row).collect()
    }
}

pub type Shared = Arc<Mutex<World>>;

/// A connection to the fake EventSub server.
pub struct Connection {
    pub path: String,
    socket: WebSocketStream<TcpStream>,
}

impl Connection {
    pub async fn send(&mut self, kind: &str, payload: Value) {
        let metadata = json!({ "message_id": "1", "message_type": kind });
        let frame = json!({ "metadata": metadata, "payload": payload });
        self.socket.send(Message::text(frame.to_string())).await.unwrap();
    }

    pub async fn welcome(&mut self, id: &str) {
        self.welcome_with_keepalive(id, 600).await;
    }

    pub async fn welcome_with_keepalive(&mut self, id: &str, seconds: u32) {
        let session = json!({
            "id": id,
            "keepalive_timeout_seconds": seconds,
            "reconnect_url": null,
            "status": "connected"
        });
        self.send("session_welcome", json!({ "session": session })).await;
    }

    pub async fn event(&mut self, kind: &str, condition: Value, event: Value) {
        let metadata = json!({
            "message_id": "1",
            "message_type": "notification",
            "subscription_type": kind,
            "subscription_version": "1"
        });
        let subscription = json!({ "condition": condition, "type": kind });
        let payload = json!({ "event": event, "subscription": subscription });
        let frame = json!({ "metadata": metadata, "payload": payload });
        self.socket.send(Message::text(frame.to_string())).await.unwrap();
    }

    pub async fn chat(&mut self, text: &str) {
        self.event("channel.chat.message", json!({}), message(text)).await;
    }

    pub async fn close(mut self, code: u16) {
        let frame = CloseFrame { code: code.into(), reason: "".into() };
        // The client may be gone already.
        let _ = self.socket.close(Some(frame)).await;
        while let Some(Ok(_)) = self.socket.next().await {}
    }

    /// Waits until the client closes it. It must not send anything before.
    pub async fn closed(mut self) {
        let end = timeout(PATIENCE, self.socket.next()).await.expect("it is closed in time");
        assert!(matches!(end, None | Some(Ok(Message::Close(_)) | Err(_))), "{end:?}");
    }

    pub async fn is_open_for(&mut self, time: Duration) -> bool {
        timeout(time, self.socket.next()).await.is_err()
    }
}

/// What Twitch sends about a message by a viewer.
pub fn message(text: &str) -> Value {
    json!({
        "badges": [],
        "broadcaster_user_id": "1",
        "broadcaster_user_login": "streamer",
        "broadcaster_user_name": "Streamer",
        "chatter_user_id": "2",
        "chatter_user_login": "viewer",
        "chatter_user_name": "Viewer",
        "message": { "fragments": [], "text": text },
        "message_id": "message",
        "reply": null,
        "source_message_id": null
    })
}

pub struct EventSub {
    connections: UnboundedReceiver<Connection>,
    pub attempts: Arc<AtomicUsize>,
    /// The status that connections are refused with, or 0.
    pub refusal: Arc<AtomicU16>,
    pub url: String,
}

impl EventSub {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (accepted, connections) = mpsc::unbounded_channel();
        let server = Self { connections, attempts: Arc::default(), refusal: Arc::default(), url };
        let (attempts, refusal) = (Arc::clone(&server.attempts), Arc::clone(&server.refusal));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                attempts.fetch_add(1, Ordering::Relaxed);
                let status = refusal.load(Ordering::Relaxed);
                let mut path = String::new();
                let check = |request: &handshake::Request, response: handshake::Response| {
                    path = request.uri().path().to_owned();
                    let Ok(status) = StatusCode::from_u16(status) else { return Ok(response) };
                    let mut refusal = handshake::ErrorResponse::new(None);
                    *refusal.status_mut() = status;
                    Err(refusal)
                };
                if let Ok(socket) = accept_hdr_async(stream, check).await {
                    let _ = accepted.send(Connection { path, socket });
                }
            }
        });
        server
    }

    pub async fn next(&mut self) -> Connection {
        timeout(PATIENCE, self.connections.recv()).await.expect("it connects in time").unwrap()
    }

    pub fn refuse_with(&self, status: u16) {
        self.refusal.store(status, Ordering::Relaxed);
    }

    pub fn attempts(&self) -> usize {
        self.attempts.load(Ordering::Relaxed)
    }
}

/// Dota, or anything else that uses the Socket.IO server.
pub struct Client {
    socket: SocketClient,
    incoming: UnboundedReceiver<Incoming>,
}

impl Client {
    /// Returns once the server has accepted it.
    pub async fn connect(address: &str) -> Self {
        let (socket, incoming) = SocketClient::connect(address);
        let client = Self { socket, incoming };
        client.sync().await;
        client
    }

    /// Returns once the server has read everything sent before.
    pub async fn sync(&self) {
        self.socket.ask("getVersion", [], PATIENCE).await.unwrap();
    }

    pub fn emit<const N: usize>(&self, name: &str, args: [Value; N]) {
        self.socket.emit(name, args);
    }

    /// Answers a command at one position.
    pub fn answer(&self, text: &str, command: &str, part: u32) {
        self.emit("say", [json!("1"), json!(text), Value::Null, json!(command), json!(part)]);
    }

    pub async fn next(&mut self) -> (String, Vec<Value>) {
        loop {
            let message = timeout(PATIENCE, self.incoming.recv()).await.expect("it is sent");
            if let Incoming::Event { name, args } = message.unwrap() {
                return (name, args);
            }
        }
    }

    pub async fn next_text(&mut self) -> String {
        let (name, args) = self.next().await;
        assert_eq!(name, "msg");
        args[2].as_str().unwrap().to_owned()
    }
}

pub struct Fixture {
    pub chat: Arc<Chat>,
    pub eventsub: EventSub,
    /// Where dota connects to.
    pub address: String,
    /// Refuses connections until the Twitch events service starts, and keeps its port reserved.
    events_port: Option<TcpSocket>,
    world: Shared,
}

impl Fixture {
    pub fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    /// Waits for something that happens in the background.
    pub async fn until(&self, is_done: impl Fn(&World) -> bool) {
        let done = async {
            while !is_done(&self.world()) {
                sleep(Duration::from_millis(1)).await;
            }
        };
        timeout(PATIENCE, done).await.expect("it happens in time");
    }

    pub async fn client(&self) -> Client {
        Client::connect(&self.address).await
    }

    /// Accepts the first EventSub connection.
    pub async fn session(&mut self) -> Connection {
        let mut connection = self.eventsub.next().await;
        connection.welcome("session").await;
        self.until(|world| !world.shards.is_empty()).await;
        connection
    }

    pub async fn start_events_service(&mut self) {
        let (service, sockets) = SocketIo::new_svc();
        let world = Arc::clone(&self.world);
        sockets.ns("/", async move |socket: SocketRef| {
            let shared = Arc::clone(&world);
            let answer = async move |socket: SocketRef, Data(options): Data<Value>| {
                let count = {
                    let mut world = shared.lock().unwrap();
                    world.conduit_requests.push(options["forceRefresh"] == true);
                    if world.ignored_conduit_requests > 0 {
                        world.ignored_conduit_requests -= 1;
                        return;
                    }
                    world.conduit_requests.iter().filter(|is_fresh| **is_fresh).count()
                };
                let conduit = json!({ "conduitId": format!("conduit-{count}") });
                socket.emit("conduitData", &conduit).unwrap();
            };
            socket.on("getConduitData", answer);
            for event in ["grant", "revoke"] {
                let world = Arc::clone(&world);
                socket.on(event, async move |Data(id): Data<String>| {
                    world.lock().unwrap().told.push((event, id));
                });
            }
        });
        let port = self.events_port.take().expect("it starts only once");
        let listener = port.listen(1024).unwrap();
        let app = Router::new().route_service("/socket.io/", service);
        tokio::spawn(async move { axum::serve(listener, app).await });
    }
}

/// Starts without the Twitch events service.
pub async fn start_alone() -> Fixture {
    let world = Shared::default();
    let web = Router::new().fallback(respond).with_state(Arc::clone(&world));
    let web = format!("http://{}", serve(web).await);
    let eventsub = EventSub::start().await;
    let events_port = TcpSocket::new_v4().unwrap();
    events_port.bind("127.0.0.1:0".parse().unwrap()).unwrap();

    let config = Config {
        client_id: "client".to_owned(),
        client_secret: "secret".to_owned(),
        bot_id: BOT.to_owned(),
        conduit_id: None,
        extension_client_id: String::new(),
        extension_secret: String::new(),
        api_url: format!("{web}/helix"),
        auth_url: format!("{web}/auth"),
        gql_url: String::new(),
    };
    let database = Arc::new(Database::new(&web, "secret").unwrap());
    let twitch = Twitch::new(config, Arc::clone(&database)).unwrap();
    let settings = Settings {
        events_url: &format!("ws://{}", events_port.local_addr().unwrap()),
        eventsub_url: format!("{}/ws", eventsub.url),
        speed: SPEED,
    };
    let Service { chat, sockets, link } = Service::new(database, twitch, settings);
    let address = format!("ws://{}", serve(sockets).await);
    tokio::spawn(link.run());
    Fixture { chat, eventsub, address, events_port: Some(events_port), world }
}

pub async fn start() -> Fixture {
    let mut fixture = start_alone().await;
    fixture.start_events_service().await;
    fixture
}

async fn serve(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, app).await });
    address
}

fn reply(status: u16, body: impl ToString) -> Response {
    (StatusCode::from_u16(status).unwrap(), body.to_string()).into_response()
}

async fn respond(State(world): State<Shared>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 100_000).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let url = reqwest::Url::parse(&format!("http://fake{}", parts.uri)).unwrap();
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    let method = parts.method.as_str();
    if let Some(table) = url.path().strip_prefix("/rest/v1/") {
        return database(&mut world.lock().unwrap(), method, table, &query, body);
    }
    match (method, url.path()) {
        ("POST", "/auth/token") => {
            reply(200, json!({ "access_token": "app", "expires_in": 5_000_000 }))
        }
        ("POST", "/helix/chat/messages") => {
            let answer = {
                let mut world = world.lock().unwrap();
                world.messages.push(body);
                world.answers.pop_front().unwrap_or_else(sent)
            };
            if let Some(gate) = answer.gate {
                let _ = gate.await;
            }
            reply(answer.status, answer.body)
        }
        ("POST", "/helix/whispers") => {
            assert_eq!(query["from_user_id"], BOT);
            let to = query["to_user_id"].clone();
            world.lock().unwrap().whispers.push((to, body));
            reply(204, "")
        }
        ("PATCH", "/helix/eventsub/conduits/shards") => {
            let mut world = world.lock().unwrap();
            let text = |value: &Value| value.as_str().unwrap().to_owned();
            let session = text(&body["shards"][0]["transport"]["session_id"]);
            world.shards.push((text(&body["conduit_id"]), session));
            if world.shard_errors > 0 {
                world.shard_errors -= 1;
                return reply(202, json!({ "data": [], "errors": [{ "id": "0" }] }));
            }
            reply(202, json!({ "data": [], "errors": [] }))
        }
        other => panic!("unexpected request {other:?}"),
    }
}

fn database(
    world: &mut World,
    method: &str,
    table: &str,
    query: &HashMap<String, String>,
    body: Value,
) -> Response {
    if method == "GET" {
        assert_eq!(table, "accounts");
        let id = query["providerAccountId"].strip_prefix("eq.").unwrap();
        if id == "stranger" {
            return reply(200, "[]");
        }
        return reply(
            200,
            json!([{
                "access_token": "token",
                "expires_in": 14_000,
                "obtainment_timestamp": null,
                "refresh_token": "refresh",
                "requires_refresh": id == BOT && world.bot_needs_refresh,
                "scope": "user:manage:whispers",
                "userId": format!("user-{id}")
            }]),
        );
    }
    if world.failing_writes > 0 {
        world.failing_writes -= 1;
        return reply(500, json!({ "message": "private" }));
    }
    let row = query.get("id").map_or("", String::as_str);
    world.writes.push((format!("{method} {table} {row}"), body));
    reply(200, "[]")
}
