//! A streamer who plays matches against the whole application state, with every other service
//! replaced by a local one.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::serve::ListenerExt;
use axum::Router;
use dotabod_common::i18n::I18n;
use dotabod_common::twitch;
use dotabod_dota::accounts::Who;
use dotabod_dota::app::{App, Inputs};
use dotabod_dota::channel::Channel;
use dotabod_dota::config::{Api, Config};
use dotabod_dota::overlay_socket;
use dotabod_dota::service::Service;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use socketioxide::extract::{AckSender, Data, SocketRef};
use socketioxide::SocketIo;
use tokio::net::TcpListener;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{sleep, timeout, Instant};
use tokio_tungstenite::tungstenite::Message;

use crate::database::{self, Shared};
use crate::mongo::{self, Collections};
use crate::redis::{FakeRedis, TIMING};
use crate::wiring::{socket_server, Sent};

const FIRST_STEAM_ID: u64 = 76_561_197_960_265_728;
pub const STEAM_ID: u32 = 777;
/// The user ID of the streamer.
pub const TOKEN: &str = "a";

/// Twitch with the predictions and clips of one channel.
#[derive(Default)]
pub struct FakeTwitch {
    pub predictions: Vec<Value>,
    pub clips: usize,
    /// `METHOD path` of every request, with the interesting part of its body.
    pub calls: Vec<String>,
    /// The status and message for the next attempts to open a prediction.
    pub refusals: Vec<(u16, &'static str)>,
    /// The next answers of Vision about a match. Afterwards it knows nothing.
    pub vision: Vec<(u16, Value)>,
    /// The next answers of DeepL, and the text and context of every request to it.
    pub translations: Vec<&'static str>,
    pub translated: Vec<(String, String)>,
    requests: usize,
}

impl FakeTwitch {
    fn answer(&mut self, method: &Method, path: &str, body: &Value) -> (u16, Value) {
        self.requests += 1;
        let data = |data: Value| (200, json!({ "data": data }));
        match (method, path) {
            (&Method::GET, "predictions") => data(json!(self.predictions)),
            (&Method::POST, "predictions") => {
                if !self.refusals.is_empty() {
                    let (status, message) = self.refusals.remove(0);
                    return (status, json!({ "message": message, "status": status }));
                }
                let id = format!("prediction-{}", self.predictions.len() + 1);
                self.calls.push(format!("open {id} {}", body["title"].as_str().unwrap()));
                let outcome = |id: &str| json!({ "id": id, "users": 1 });
                let prediction = json!({
                    "id": id, "outcomes": [outcome("won"), outcome("lost")], "status": "ACTIVE"
                });
                self.predictions.insert(0, prediction.clone());
                data(json!([prediction]))
            }
            (&Method::PATCH, "predictions") => {
                let found = self.predictions.iter_mut().find(|one| one["id"] == body["id"]);
                found.unwrap()["status"] = body["status"].clone();
                let how = body["winning_outcome_id"].as_str().or(body["status"].as_str());
                let id = body["id"].as_str().unwrap();
                self.calls.push(format!("end {id} {}", how.unwrap()));
                data(json!([{}]))
            }
            (&Method::POST, "streams/markers") => (404, json!({ "message": "offline" })),
            (&Method::POST, "clips") => {
                self.clips += 1;
                self.calls.push("clip".to_owned());
                data(json!([{ "id": format!("clip-{}", self.clips) }]))
            }
            (&Method::GET, "clips") => data(json!([{ "duration": 30, "id": "clip-1" }])),
            (_, "extensions/pubsub") => (204, Value::Null),
            (_, path) if path.starts_with("match/") => {
                if self.vision.is_empty() {
                    (404, Value::Null)
                } else {
                    self.vision.remove(0)
                }
            }
            (_, path) if path.starts_with("detect") => (200, json!({})),
            (_, "v2/translate") => {
                let field = |name: &str| body[name].as_str().unwrap().to_owned();
                self.translated.push((field("text"), field("context")));
                (200, json!({ "translations": [{ "text": self.translations.remove(0) }] }))
            }
            (_, "token") => (200, json!({ "access_token": "app", "expires_in": 5_000_000 })),
            other => panic!("unexpected request {other:?}"),
        }
    }
}

async fn answer_twitch(
    State(twitch): State<Arc<Mutex<FakeTwitch>>>,
    request: Request<Body>,
) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 100_000).await.unwrap();
    let path = parts.uri.path().trim_start_matches('/');
    let body = if path == "v2/translate" {
        form_urlencoded::parse(&body).map(|(name, value)| (name, json!(value))).collect()
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };
    let mut twitch = twitch.lock().unwrap();
    if path.starts_with("detect") {
        twitch.calls.push(parts.uri.to_string());
    }
    let (status, answer) = twitch.answer(&parts.method, path, &body);
    (StatusCode::from_u16(status).unwrap(), answer.to_string()).into_response()
}

/// Steam's answers by request, and what it was asked.
#[derive(Default)]
pub struct FakeSteam {
    /// What `getMatchMinimalDetails` finds next. The last one stays.
    pub matches: Vec<Value>,
    pub asked: Vec<String>,
}

async fn steam_server(steam: &Arc<Mutex<FakeSteam>>) -> String {
    let (layer, io) = SocketIo::new_layer();
    let steam = Arc::clone(steam);
    io.ns("/", async move |socket: SocketRef| {
        let state = Arc::clone(&steam);
        let details = async move |Data(request): Data<Value>, ack: AckSender| {
            let answer = {
                let mut steam = state.lock().unwrap();
                steam.asked.push(format!("match {}", request["match_id"]));
                let answer = steam.matches.first().cloned().unwrap_or_default();
                if steam.matches.len() > 1 {
                    steam.matches.remove(0);
                }
                answer
            };
            ack.send(&(Value::Null, json!({ "matches": [answer] }))).unwrap();
        };
        socket.on("getMatchMinimalDetails", details);
        socket.on("getCards", async |Data(accounts): Data<Vec<u32>>, ack: AckSender| {
            let card = |id: &u32| json!({ "account_id": id, "leaderboard_rank": 0, "rank_tier": 53 });
            let cards: Vec<_> = accounts.iter().map(card).collect();
            ack.send(&(Value::Null, cards)).unwrap();
        });
        socket.on("getPlayerSummaries", async |Data(accounts): Data<Vec<u32>>, ack: AckSender| {
            let summary = |id: &u32| {
                json!({ "account_id": id, "country_code": "SE", "persona_name": format!("Steam {id}") })
            };
            let summaries: Vec<_> = accounts.iter().map(summary).collect();
            ack.send(&(Value::Null, summaries)).unwrap();
        });
        socket.on("getCard", async |ack: AckSender| {
            ack.send(&(Value::Null, json!({ "leaderboard_rank": 42 }))).unwrap();
        });
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("ws://{}", listener.local_addr().unwrap());
    // Otherwise a second answer waits 40 ms for the first one.
    let listener = listener.tap_io(|socket| socket.set_nodelay(true).unwrap());
    tokio::spawn(async move { axum::serve(listener, Router::new().layer(layer)).await });
    address
}

pub struct Stage {
    pub app: Arc<App>,
    pub redis: Arc<FakeRedis>,
    pub tables: Shared,
    pub mongo: Collections,
    pub twitch: Arc<Mutex<FakeTwitch>>,
    pub steam: Arc<Mutex<FakeSteam>>,
    /// Lines for twitch-chat.
    sent: Sent,
    /// Events that an overlay received, as `name arguments`.
    overlay: Sent,
    /// Keeps the channel open.
    pub matches: UnboundedReceiver<Arc<Channel>>,
    addresses: Addresses,
    clock: AtomicU32,
}

#[derive(Clone)]
struct Addresses {
    mongo: String,
    redis: String,
    database: String,
    steam: String,
    chat: String,
    web: String,
}

impl Addresses {
    fn config(&self) -> Config {
        Config {
            // Chat and bets then wait, so that tests decide when they happen.
            is_dev: false,
            database_url: self.database.clone(),
            database_secret: "secret".to_owned(),
            redis_url: self.redis.clone(),
            redis_timing: TIMING,
            mongo_url: self.mongo.clone(),
            steam_url: self.steam.clone(),
            chat_url: self.chat.clone(),
            events_url: self.chat.clone(),
            vision: Some(Api { url: self.web.clone(), key: "key".to_owned() }),
            deepl: Some(Api { url: self.web.clone(), key: "key".to_owned() }),
            patch_url: None,
            reads_game_clips: false,
            locales: "unused".into(),
            twitch: twitch::Config {
                client_id: "client".to_owned(),
                client_secret: "secret".to_owned(),
                bot_id: "1".to_owned(),
                conduit_id: None,
                extension_client_id: "client".to_owned(),
                extension_secret: "c2VjcmV0".to_owned(),
                api_url: self.web.clone(),
                auth_url: self.web.clone(),
                gql_url: self.web.clone(),
            },
        }
    }

    async fn start(&self) -> (Arc<App>, Inputs) {
        let text = include_str!("../../../dota/locales/en/translation.json");
        let english: Value = serde_json::from_str(text).unwrap();
        let english = I18n::new(json!({ "en": english }).as_object().unwrap());
        let (app, inputs) = App::start(self.config(), english).await.unwrap();
        while !app.steam.is_connected() || !app.chat.is_connected() {
            sleep(Duration::from_millis(2)).await;
        }
        (app, inputs)
    }
}

pub const PLAYING: &str = "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS";
pub const POST_GAME: &str = "DOTA_GAMERULES_STATE_POST_GAME";

impl Stage {
    /// A live streamer with Pro, 3000 MMR and one linked account.
    pub async fn new() -> Self {
        Self::with(json!({})).await
    }

    /// `changes` replace columns of the streamer.
    pub async fn with(changes: Value) -> Self {
        let (redis, redis_url) = FakeRedis::listen().await;
        let (tables, database_url) = database::listen().await;
        let (mongo, mongo_url) = mongo::listen().await;
        let mut user = json!({
            "Account": { "providerAccountId": "7", "requires_refresh": false,
                "scope": "channel:bot" },
            "SteamAccount": [{ "leaderboard_rank": null, "mmr": 3000, "name": "Anna",
                "steam32Id": STEAM_ID }],
            "banned_at": null, "beta_tester": false, "id": TOKEN, "locale": "en", "mmr": 0,
            "name": "anna", "settings": [], "steam32Id": null, "stream_online": true,
            "stream_start_date": null,
            "subscriptions": [{ "id": "s", "isGift": false, "status": "ACTIVE", "tier": "PRO" }]
        });
        user.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        {
            let mut tables = tables.lock().unwrap();
            tables.insert("users", [user]);
            tables.insert(
                "steam_accounts",
                [json!({ "id": "s1", "mmr": 3000, "steam32Id": STEAM_ID, "userId": TOKEN })],
            );
            tables.insert(
                "accounts",
                [json!({
                    "access_token": "access", "expires_in": 86_400, "id": "t1",
                    "obtainment_timestamp": null, "provider": "twitch",
                    "providerAccountId": "7", "refresh_token": "refresh",
                    "requires_refresh": false, "userId": TOKEN,
                    "scope": "channel:bot channel:read:predictions channel:manage:predictions \
                        clips:edit channel:manage:broadcast"
                })],
            );
        }
        let (twitch, steam) = (Arc::default(), Arc::default());
        let web = Router::new().fallback(answer_twitch).with_state(Arc::clone(&twitch));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, web).await });
        let sent = Sent::default();
        let addresses = Addresses {
            mongo: mongo_url,
            redis: redis_url,
            database: database_url,
            steam: steam_server(&steam).await,
            chat: socket_server(&sent).await.0,
            web: web_url,
        };
        let (app, inputs) = addresses.start().await;
        let overlay = watch_overlay(&app, inputs.overlays).await;
        Self {
            app,
            redis,
            tables,
            mongo,
            twitch,
            steam,
            sent,
            overlay,
            matches: inputs.matches,
            addresses,
            clock: AtomicU32::new(100),
        }
    }

    /// Replaces the process, which loses everything that was only in memory.
    pub async fn restart(&mut self) {
        let (app, inputs) = self.addresses.start().await;
        self.overlay = watch_overlay(&app, inputs.overlays).await;
        self.app = app;
        self.matches = inputs.matches;
    }

    pub fn channel(&self) -> Arc<Channel> {
        self.app.channels.get(Who::Token(TOKEN)).unwrap()
    }

    /// A packet from the middle of a match, with parts replaced by `changes`.
    pub fn packet(&self, match_id: &str, changes: Value) -> Value {
        let clock = self.clock.fetch_add(1, Ordering::Relaxed);
        let mut packet = json!({
            "auth": { "token": TOKEN },
            "hero": { "alive": true, "id": 1, "name": "npc_dota_hero_antimage" },
            "items": { "teleport0": { "name": "item_tpscroll", "purchaser": 3 } },
            "map": {
                "clock_time": clock, "customgamename": "", "dire_score": 4,
                "game_state": PLAYING, "game_time": clock + 90, "matchid": match_id,
                "radiant_score": 3, "win_team": "none"
            },
            "player": {
                "accountid": STEAM_ID.to_string(), "activity": "playing", "assists": 5,
                "deaths": 2, "kill_list": {}, "kills": 9, "name": "Anna",
                "steamid": (FIRST_STEAM_ID + u64::from(STEAM_ID)).to_string(),
                "team_name": "radiant"
            },
            "previously": {}
        });
        merge(&mut packet, changes);
        packet
    }

    /// Sends one packet and waits until it was acted on.
    pub async fn send(&self, match_id: &str, changes: Value) {
        let packet = self.packet(match_id, changes);
        let reply = self.app.receive(packet.as_object().unwrap().clone()).await;
        assert_eq!(reply.body, r#"{"status":"ok"}"#);
        self.settle().await;
    }

    /// Waits until nothing asks another service anymore.
    pub async fn settle(&self) {
        let requests = || {
            let tables = self.tables.lock().unwrap();
            let database = tables.reads + tables.writes.len();
            let steam = self.steam.lock().unwrap().asked.len();
            let redis = self.redis.commands.load(Ordering::Relaxed);
            let mongo = self.mongo.lock().unwrap().requests;
            database + steam + redis + mongo + self.twitch.lock().unwrap().requests
        };
        let (mut before, mut quiet) = (requests(), 0);
        while quiet < 3 {
            sleep(Duration::from_millis(8)).await;
            let now = requests();
            quiet = if now == before { quiet + 1 } else { 0 };
            before = now;
        }
    }

    /// Moves the clock forward, which can end connections.
    pub async fn pass(&self, time: Duration) {
        tokio::time::pause();
        tokio::time::advance(time).await;
        tokio::time::resume();
        let app = &self.app;
        while !app.store.is_ready() || !app.steam.is_connected() || !app.chat.is_connected() {
            sleep(Duration::from_millis(5)).await;
        }
        self.settle().await;
    }

    /// Runs everything that waits for a delay, also what that adds.
    pub async fn run_delayed(&self) {
        for _ in 0..3 {
            self.app.queue.run_due(Instant::now() + Duration::from_secs(3600));
            self.settle().await;
        }
    }

    /// Plays long enough for a bet to open.
    pub async fn play(&self, match_id: &str, changes: Value) {
        for _ in 0..3 {
            self.send(match_id, changes.clone()).await;
        }
        self.run_delayed().await;
    }

    /// The packet in which `team` wins.
    pub async fn win(&self, match_id: &str, team: &str) {
        let map = json!({ "game_state": POST_GAME, "win_team": team });
        let before = json!({ "map": { "game_state": PLAYING, "win_team": "none" } });
        self.send(match_id, json!({ "map": map, "previously": before })).await;
    }

    pub fn row(&self, match_id: &str) -> Value {
        let rows = self.tables.lock().unwrap().all("matches");
        let mut found = rows.into_iter().filter(|row| row["matchId"] == match_id);
        let row = found.next().unwrap_or_default();
        assert!(found.next().is_none(), "the match was stored twice");
        row
    }

    pub fn mmr(&self) -> Value {
        self.tables.lock().unwrap().row("steam_accounts", "s1")["mmr"].clone()
    }

    /// Requests to Twitch since the last call.
    pub fn twitch_calls(&self) -> Vec<String> {
        std::mem::take(&mut self.twitch.lock().unwrap().calls)
    }

    /// Chat lines since the last call.
    pub fn chat(&self) -> Vec<String> {
        let lines = std::mem::take(&mut *self.sent.lock().unwrap());
        let text = |line: &String| {
            let args: Value = serde_json::from_str(line.strip_prefix("say ")?).unwrap();
            assert_eq!(args[0], "7");
            Some(args[1].as_str()?.to_owned())
        };
        lines.iter().filter_map(text).collect()
    }

    /// Like `overlay`, but waits for the first event. The first lookup in MongoDB takes longer than
    /// `settle` waits, because the client has to find the server.
    pub async fn next_overlay(&self, name: &str) -> Vec<Value> {
        let arrives = async {
            loop {
                let events = self.overlay(name);
                if !events.is_empty() {
                    return events;
                }
                sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(Duration::from_secs(5), arrives).await.expect("an event for the overlay")
    }

    /// What an overlay received under this name since the last call.
    pub fn overlay(&self, name: &str) -> Vec<Value> {
        let mut events = self.overlay.lock().unwrap();
        let found = events.iter().filter_map(|event| {
            serde_json::from_str(event.strip_prefix(name)?.strip_prefix(' ')?).ok()
        });
        let found = found.collect();
        events.retain(|event| !event.starts_with(&format!("{name} ")));
        found
    }
}

fn merge(into: &mut Value, changes: Value) {
    match (into, changes) {
        (Value::Object(into), Value::Object(changes)) => {
            for (key, value) in changes {
                merge(into.entry(key).or_insert(Value::Null), value);
            }
        }
        (into, changes) => *into = changes,
    }
}

/// Opens the streamer's overlay and records what it receives.
async fn watch_overlay(app: &Arc<App>, server: overlay_socket::Server) -> Sent {
    let router = overlay_socket::router(Service::new(Arc::clone(app)), server);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let url = format!("ws://{address}/socket.io/?EIO=4&transport=websocket");
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let events = Sent::default();
    let (record, connected) = (Arc::clone(&events), Arc::new(tokio::sync::Notify::new()));
    let ready = Arc::clone(&connected);
    tokio::spawn(async move {
        while let Some(Ok(message)) = socket.next().await {
            let Message::Text(text) = message else { continue };
            if text.starts_with('0') {
                let hello = format!(r#"40{{"token":"{TOKEN}"}}"#);
                socket.send(Message::text(hello)).await.unwrap();
            } else if text == "2" {
                socket.send(Message::text("3")).await.unwrap();
            } else if text.starts_with("40") {
                ready.notify_one();
            } else if let Some(event) = text.strip_prefix("42") {
                let event: Vec<Value> = serde_json::from_str(event).unwrap();
                let [name, args @ ..] = event.as_slice() else { continue };
                let args = if let [one] = args { one.clone() } else { json!(args) };
                record.lock().unwrap().push(format!("{} {args}", name.as_str().unwrap()));
            }
        }
    });
    timeout(Duration::from_secs(5), connected.notified()).await.expect("an open overlay");
    // What every new overlay gets is of no interest to the tests.
    sleep(Duration::from_millis(40)).await;
    events.lock().unwrap().clear();
    events
}
