//! What the command tests share.

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use axum::http::{Method, Uri};
use axum::Router;
use dotabod_common::database::Database;
use dotabod_common::i18n::I18n;
use dotabod_common::twitch::{Config, Twitch};
use jiff::Timestamp;
use serde_json::{json, Value};

use super::lobby::Games;
use super::parse::{parse, Parsed};
use crate::packet::Object;
use crate::roster::{resolve, Lookup, Roster};
use crate::settings::{Settings, Subscription};
use crate::streamer::Streamer;

pub fn english() -> I18n {
    let text = include_str!("../../../dota/locales/en/translation.json");
    let messages: Value = serde_json::from_str(text).expect("valid translations");
    I18n::new(json!({ "en": messages }).as_object().expect("an object"))
}

/// A streamer with a Pro subscription.
pub fn pro(settings: &[(&str, Value)]) -> Streamer {
    let settings = settings.iter().map(|(key, value)| ((*key).to_owned(), value.clone()));
    Streamer {
        locale: "en".to_owned(),
        name: "Streamer".to_owned(),
        settings: Settings::new(settings),
        subscription: Some(Subscription {
            id: "s1".to_owned(),
            is_gift: false,
            status: "ACTIVE".to_owned(),
            tier: "PRO".to_owned(),
        }),
        ..Streamer::default()
    }
}

/// Every language the service ships with.
pub fn all_languages() -> I18n {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../dota/locales");
    let mut resources = Object::new();
    for entry in std::fs::read_dir(folder).expect("the locale folder") {
        let entry = entry.expect("a language");
        let text = std::fs::read_to_string(entry.path().join("translation.json"));
        let messages = serde_json::from_str(&text.expect("a file")).expect("valid translations");
        resources.insert(entry.file_name().into_string().expect("a name"), messages);
    }
    I18n::new(&resources)
}

type Sent = Arc<Mutex<Vec<String>>>;

/// A server that gives every request the same answer and records what it was asked.
pub async fn serve(answer: Value) -> (String, Sent) {
    let sent = Sent::default();
    let record = Arc::clone(&sent);
    let app = Router::new().fallback(move |uri: Uri| async move {
        record.lock().expect("the log").push(uri.to_string());
        answer.to_string()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let url = format!("http://{}", listener.local_addr().expect("an address"));
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, sent)
}

/// A database with the same rows for every query.
pub async fn database(rows: Value) -> (Database, Sent) {
    let (url, sent) = serve(rows).await;
    (Database::new(&url, "secret").expect("a client"), sent)
}

/// Twitch, with the bot's own account in the database. Records the requests to the API.
pub async fn twitch(banned: bool, subscriber_only: bool) -> (Twitch, Sent) {
    let sent = Sent::default();
    let record = Arc::clone(&sent);
    let app = Router::new().fallback(move |method: Method, uri: Uri, body: String| async move {
        if !uri.path().starts_with("/helix") {
            let account = json!([{
                "access_token": "token", "expires_in": 14_000,
                "obtainment_timestamp": Timestamp::now().to_string(), "refresh_token": "refresh",
                "requires_refresh": banned,
                "scope": "moderator:manage:banned_users moderator:manage:chat_settings"
            }]);
            return account.to_string();
        }
        record.lock().expect("the log").push(format!("{method} {uri} {body}"));
        let settings = json!({ "emote_mode": false, "subscriber_mode": subscriber_only });
        json!({ "data": [settings] }).to_string()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let url = format!("http://{}", listener.local_addr().expect("an address"));
    tokio::spawn(async move { axum::serve(listener, app).await });
    let config = Config {
        client_id: "client".to_owned(),
        client_secret: "hidden".to_owned(),
        bot_id: "99".to_owned(),
        conduit_id: None,
        extension_client_id: String::new(),
        extension_secret: String::new(),
        api_url: format!("{url}/helix"),
        auth_url: format!("{url}/auth"),
        gql_url: format!("{url}/gql"),
    };
    let database = Database::new(&url, "secret").expect("a client");
    (Twitch::new(config, Arc::new(database)).expect("a client"), sent)
}

/// One chat message and what Node answers in each language.
pub struct Replay(Value);

pub struct Case {
    pub streamer: Streamer,
    pub packet: Option<Object>,
    pub roster: Roster,
    pub parsed: Parsed,
    pub multi_account: bool,
    /// What the database answers to everything.
    pub rows: Value,
    pub game: Game,
    /// The live stats from Steam.
    pub realtime: Value,
}

pub fn replay() -> Vec<Replay> {
    let cases = include_str!("../../data/command_replies.json");
    let cases: Vec<Value> = serde_json::from_str(cases).expect("valid cases");
    cases.into_iter().map(Replay).collect()
}

/// The stored game, which is the same for every match.
pub struct Game {
    pub game: Option<Value>,
    pub history: Vec<Value>,
}

impl Lookup for Game {
    type Error = Infallible;

    async fn game(&self, _match_id: &str) -> Result<Option<Value>, Infallible> {
        Ok(self.game.clone())
    }

    async fn vision(&self, _match_id: &str) -> Option<Value> {
        None
    }
}

impl Games for Game {
    async fn history(&self, _account_id: u32) -> Result<Vec<Value>, Infallible> {
        Ok(self.history.clone())
    }
}

impl Replay {
    pub fn text(&self) -> &str {
        self.0["text"].as_str().expect("a message")
    }

    /// Lists of `[text, whether it replies to the viewer]` by language.
    pub fn replies(&self) -> &Object {
        self.0["replies"].as_object().expect("replies")
    }

    pub async fn load(&self) -> Case {
        let packet = self.0["packet"].as_object().cloned();
        let history = self.0["history"].as_array().cloned().unwrap_or_default();
        let game = Game { game: self.0.get("game").cloned(), history };
        let roster = match &packet {
            Some(packet) => {
                let Ok(roster) = resolve(packet, &game).await;
                roster
            }
            None => Roster::default(),
        };
        let settings = self.0["settings"].as_object().cloned().unwrap_or_default();
        let settings: Vec<_> =
            settings.iter().map(|(key, value)| (&**key, value.clone())).collect();
        let mut streamer = pro(&settings);
        streamer.name = "streamer".to_owned();
        streamer.mmr = self.0["mmr"].as_f64().unwrap_or(5000.0);
        streamer.steam_id = match &self.0["steamId"] {
            Value::Bool(false) => None,
            _ => Some(99_999),
        };
        Case {
            game,
            realtime: self.0["realtime"].clone(),
            streamer,
            packet,
            roster,
            parsed: parse(self.text()).expect("a command"),
            multi_account: self.0["multiAccount"] == true,
            rows: self.0.get("rows").cloned().unwrap_or_else(|| json!([])),
        }
    }
}
