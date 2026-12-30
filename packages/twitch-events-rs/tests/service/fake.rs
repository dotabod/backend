use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Router;
use dotabod_common::database::Database;
use dotabod_common::twitch::{Config, Twitch};
use dotabod_twitch_events::Events;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::time::{sleep, timeout};

pub const BOT: &str = "999";
pub const CRITICAL: [&str; 4] =
    ["channel.chat.message", "stream.offline", "stream.online", "user.update"];
pub const OTHERS: [&str; 7] = [
    "channel.poll.begin",
    "channel.poll.end",
    "channel.poll.progress",
    "channel.prediction.begin",
    "channel.prediction.end",
    "channel.prediction.lock",
    "channel.prediction.progress",
];
const PER_PAGE: usize = 4;
/// Waits take a thousandth of the time.
const SPEED: u32 = 1000;

pub struct World {
    pub accounts: Vec<Value>,
    pub settings: Vec<Value>,
    pub users: Vec<Value>,
    /// The most rows the database returns at once.
    pub max_rows: usize,
    /// How many of the next account lookups find nothing.
    pub hidden_accounts: usize,
    /// `METHOD table` and content of every write.
    pub writes: Vec<(String, Value)>,

    /// The ID of each subscription by channel and type.
    pub subscriptions: BTreeMap<(String, String), String>,
    /// Listed after those.
    pub unusual: Vec<Value>,
    /// Which page fails, how often, and with what. Status 200 stands for an unreadable page.
    pub broken_page: Option<(usize, usize, u16)>,
    pub pages: Vec<usize>,
    /// Status and message for the next requests that create a subscription.
    pub refusals: VecDeque<(u16, &'static str)>,
    /// The same for every request about a type.
    pub refused: HashMap<&'static str, (u16, &'static str)>,
    /// `channel type` of every request that creates a subscription.
    pub creates: Vec<String>,
    pub deletes: Vec<String>,
    pub moderator: (u16, &'static str),
    pub moderator_requests: usize,
    pub app_tokens: usize,
    pub conduits: Value,
    pub stream: Value,
}

pub type Shared = Arc<Mutex<World>>;

pub struct Service {
    pub events: Arc<Events>,
    world: Shared,
}

impl Service {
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
        timeout(Duration::from_secs(5), done).await.expect("it happens in time");
    }
}

impl World {
    pub fn add_account(&mut self, id: &str) {
        self.accounts.push(json!({
            "access_token": "token",
            "expires_in": 14_000,
            "obtainment_timestamp": null,
            "provider": "twitch",
            "providerAccountId": id,
            "refresh_token": "refresh",
            "requires_refresh": false,
            "scope": "channel:bot channel:manage:moderators",
            "userId": format!("user-{id}")
        }));
        self.users.push(json!({ "banned_at": null, "id": format!("user-{id}") }));
    }

    pub fn add_subscriptions(&mut self, id: &str, types: &[&str]) {
        for event in types {
            let key = (id.to_owned(), (*event).to_owned());
            self.subscriptions.insert(key, format!("{id}-{event}"));
        }
    }

    pub fn turn_off(&mut self, id: &str, reason: &str) {
        self.settings.push(json!({
            "disable_reason": reason,
            "key": "commandDisable",
            "userId": format!("user-{id}"),
            "value": true
        }));
    }

    pub fn written(&self, table: &str) -> Vec<&Value> {
        let table = format!(" {table}");
        self.writes.iter().filter(|(to, _)| to.ends_with(&table)).map(|(_, row)| row).collect()
    }

    fn database(&mut self, method: &str, table: &str, query: &HashMap<String, String>) -> Value {
        let rows = match table {
            "accounts" if self.hidden_accounts > 0 && query.contains_key("providerAccountId") => {
                self.hidden_accounts -= 1;
                return json!([]);
            }
            "accounts" => &mut self.accounts,
            "settings" => &mut self.settings,
            "users" => &mut self.users,
            _ => return json!([]),
        };
        if method != "GET" {
            return json!([]);
        }
        let matches = |row: &&Value| {
            query.iter().all(|(column, filter)| {
                let Some((operator, wanted)) = filter.split_once('.') else { return true };
                let text = match &row[column] {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                match operator {
                    "eq" => text == wanted,
                    "neq" => text != wanted,
                    "gt" => *text > *wanted,
                    "ilike" => text.contains(wanted.trim_matches('%')),
                    _ => true,
                }
            })
        };
        let limit = query.get("limit").and_then(|limit| limit.parse().ok()).unwrap_or(1000);
        rows.iter().filter(matches).take(self.max_rows.min(limit)).cloned().collect()
    }

    fn list(&mut self, query: &HashMap<String, String>) -> Response {
        let page = query.get("after").map_or(0, |after| after.parse().unwrap());
        self.pages.push(page);
        if let Some((broken, times, status)) = &mut self.broken_page {
            if *broken == page && *times > 0 {
                *times -= 1;
                return refuse(*status, "try later");
            }
        }
        let regular = self.subscriptions.iter().map(|((channel, event), id)| {
            let key = if event == "user.update" { "user_id" } else { "broadcaster_user_id" };
            json!({
                "condition": { key: channel },
                "id": id,
                "status": "enabled",
                "transport": { "method": "conduit" },
                "type": event
            })
        });
        let all: Vec<Value> = regular.chain(self.unusual.iter().cloned()).collect();
        let next = (page + 1) * PER_PAGE;
        let pagination =
            if next < all.len() { json!({ "cursor": (page + 1).to_string() }) } else { json!({}) };
        let data: Vec<_> = all.iter().skip(page * PER_PAGE).take(PER_PAGE).collect();
        answer(200, &json!({ "data": data, "pagination": pagination, "total": all.len() }))
    }

    fn create(&mut self, body: &Value) -> Response {
        let event = body["type"].as_str().unwrap();
        assert_eq!(body["transport"], json!({ "conduit_id": "conduit", "method": "conduit" }));
        let condition = &body["condition"];
        if event.starts_with("user.authorization") {
            assert_eq!(*condition, json!({ "client_id": "client" }));
            return refuse(409, "subscription already exists");
        }
        let channel = condition["broadcaster_user_id"].as_str().or(condition["user_id"].as_str());
        let channel = channel.unwrap();
        self.creates.push(format!("{channel} {event}"));
        let refusal = self.refusals.pop_front().or(self.refused.get(event).copied());
        if let Some((status, message)) = refusal {
            return refuse(status, message);
        }
        let key = (channel.to_owned(), event.to_owned());
        if self.subscriptions.contains_key(&key) {
            return refuse(409, "subscription already exists");
        }
        let id = format!("new-{channel}-{event}");
        self.subscriptions.insert(key, id.clone());
        answer(202, &json!({ "data": [{ "id": id, "status": "enabled" }] }))
    }
}

fn answer(status: u16, body: &Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), body.to_string()).into_response()
}

fn refuse(status: u16, message: &str) -> Response {
    answer(status, &json!({ "message": message, "status": status }))
}

async fn respond(State(world): State<Shared>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 100_000).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let url = reqwest::Url::parse(&format!("http://fake{}", parts.uri)).unwrap();
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    let method = parts.method.as_str();
    let mut world = world.lock().unwrap();
    if let Some(table) = url.path().strip_prefix("/rest/v1/") {
        if method != "GET" {
            world.writes.push((format!("{method} {table}"), body));
        }
        return answer(200, &world.database(method, table, &query));
    }
    match (method, url.path()) {
        ("POST", "/auth/token") => {
            world.app_tokens += 1;
            answer(200, &json!({ "access_token": "app", "expires_in": 5_000_000 }))
        }
        ("GET", "/helix/eventsub/subscriptions") => world.list(&query),
        ("POST", "/helix/eventsub/subscriptions") => world.create(&body),
        ("DELETE", "/helix/eventsub/subscriptions") => {
            let id = &query["id"];
            world.subscriptions.retain(|_, other| other != id);
            world.deletes.push(id.clone());
            answer(204, &Value::Null)
        }
        ("GET", "/helix/eventsub/conduits") => answer(200, &json!({ "data": world.conduits })),
        ("POST", "/helix/eventsub/conduits") => refuse(500, "no conduit"),
        ("POST", "/helix/moderation/moderators") => {
            assert_eq!(query["user_id"], BOT);
            world.moderator_requests += 1;
            let (status, message) = world.moderator;
            refuse(status, message)
        }
        ("GET", "/helix/streams") => answer(200, &json!({ "data": world.stream })),
        ("GET", "/helix/users") => answer(
            200,
            &json!({ "data": [{
                "id": query["id"], "login": "cool", "display_name": "Cool",
                "created_at": "2016-12-14T20:32:28Z"
            }] }),
        ),
        other => panic!("unexpected request {other:?}"),
    }
}

/// Starts with these accounts and the bot's own, and without subscriptions.
pub async fn start(ids: &[&str]) -> Service {
    let mut world = World {
        accounts: vec![],
        settings: vec![],
        users: vec![],
        max_rows: 1000,
        hidden_accounts: 0,
        writes: vec![],
        subscriptions: BTreeMap::new(),
        unusual: vec![],
        broken_page: None,
        pages: vec![],
        refusals: VecDeque::new(),
        refused: HashMap::new(),
        creates: vec![],
        deletes: vec![],
        moderator: (204, ""),
        moderator_requests: 0,
        app_tokens: 0,
        conduits: json!([{ "id": "conduit" }]),
        stream: json!([]),
    };
    for id in ids {
        world.add_account(id);
    }
    world.add_account(BOT);
    // The bot's own channel is no streamer.
    world.accounts.last_mut().unwrap()["scope"] = "user:bot".into();

    let world = Arc::new(Mutex::new(world));
    let app = Router::new().fallback(respond).with_state(Arc::clone(&world));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let config = Config {
        client_id: "client".to_owned(),
        client_secret: "secret".to_owned(),
        bot_id: BOT.to_owned(),
        conduit_id: None,
        extension_client_id: String::new(),
        extension_secret: String::new(),
        api_url: format!("{url}/helix"),
        auth_url: format!("{url}/auth"),
        gql_url: String::new(),
    };
    let database = Arc::new(Database::new(&url, "secret").unwrap());
    let twitch = Twitch::new(config, Arc::clone(&database)).unwrap();
    Service { events: Arc::new(Events::new(database, twitch, SPEED)), world }
}
