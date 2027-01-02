//! The Socket.IO server that dota asks. Port of `index.ts`. Every request except `getVersion` is
//! answered with `(error, result)`.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use dotabod_common::{log, MAX_WAITING};
use mongodb::bson::Bson;
use serde::Serialize;
use serde_json::{json, Value};
use socketioxide::extract::{AckSender, SocketRef, TryData};
use socketioxide::SocketIo;
use tokio::time::{sleep, timeout};

use crate::account::Account;
use crate::cards::{account_id, Cards};
use crate::js::{self, ArrayReply, DocumentReply};
use crate::proto::{
    gcmsg, MatchesMinimal, MatchesMinimalRequest, SpectateFriend, SpectateFriendResponse,
};
use crate::realtime::{retry_delay, Environment, Realtime, Request, ROOM};
use crate::session::{Link, Session, Steam};
use crate::source_tv;
use crate::store::Store;
use crate::summaries::{steam_id, Summaries};
use crate::ttl_cache::Lookups;

const ANSWER_WITHIN: Duration = Duration::from_secs(30);
/// The default of the JavaScript server.
const LARGEST_MESSAGE: usize = 1_000_000;
const NO_CARD: &str = "Error getting medal";
const NOT_CONNECTED: &str = "Steam not connected";

/// What a failed request asked for, and with which arguments. Node only logs some of them.
type Describe<D> = fn(&D) -> (&'static str, Value);

pub struct Config {
    pub account: Account,
    pub environment: Environment,
    pub api: String,
    pub api_key: Option<String>,
    pub mongo: Option<String>,
    pub version: Option<String>,
}

struct Service {
    steam: Steam,
    cards: Arc<Cards>,
    summaries: Summaries,
    realtime: Arc<Realtime>,
    version: Option<String>,
}

/// Returns the server and the session, which has to be run.
pub fn build(config: Config) -> (Router, Session, Steam) {
    let Config { account, environment, api, api_key, mongo, version } = config;
    let http = reqwest::Client::new();
    let production = environment == Environment::Production;
    let (session, steam) = Session::new(account, http.clone(), api.clone(), production);
    let store = Arc::new(Store::new(mongo));
    let cards = Arc::new(Cards::new(steam.clone(), Arc::clone(&store)));
    let (server, sockets) = SocketIo::builder()
        .max_payload(LARGEST_MESSAGE as u64)
        .ws_max_message_size(LARGEST_MESSAGE)
        .max_buffer_size(MAX_WAITING)
        .build_svc();
    if production {
        tokio::spawn(source_tv::run(steam.clone(), Arc::clone(&store)));
    }
    let service = Arc::new(Service {
        steam: steam.clone(),
        summaries: Summaries::new(steam.clone(), http.clone(), api.clone(), api_key.clone()),
        realtime: Arc::new(Realtime {
            cards: Arc::clone(&cards),
            store,
            sockets: sockets.clone(),
            http,
            api,
            key: api_key,
            environment,
            lookups: Lookups::default(),
        }),
        cards,
        version,
    });
    sockets.ns("/", move |socket: SocketRef| {
        let service = Arc::clone(&service);
        async move { connected(&service, &socket) }
    });
    (Router::new().route_service("/socket.io/", server), session, steam)
}

fn connected(service: &Arc<Service>, socket: &SocketRef) {
    log::info("Found a connection!", json!({}));
    socket.join(ROOM);
    socket.on_disconnect(async || log::info("We lost the server!", json!({})));

    let version = service.version.clone();
    socket.on("getVersion", async move |ack: AckSender| {
        let _ = ack.send(&version);
    });

    on(service, socket, "getCard", None, async |service, account: Value| {
        let account = serde_json::from_value(account).map_err(|_| NO_CARD)?;
        let card = service.cards.get(account).await.ok_or(NO_CARD)?;
        Ok(Answer::Document(Arc::new(js::document(&*card))))
    });

    let describe: Describe<(Value, Value)> =
        |(accounts, refresh)| ("cards", json!({ "accountIds": accounts, "refetchCards": refresh }));
    on(service, socket, "getCards", Some(describe), async |service, (accounts, refresh)| {
        let accounts = accounts.as_array().map(Vec::as_slice).unwrap_or_default();
        service.cards.get_all(accounts, refresh == true).await.map(Answer::Array)
    });

    on(service, socket, "getPlayerSummaries", None, async |service, accounts: Value| {
        let accounts = accounts.as_array().map(Vec::as_slice).unwrap_or_default();
        Ok(Answer::json(&service.summaries.get(accounts).await))
    });

    // Dota only calls this if ENABLE_SPECTATE_FRIEND_GAME is on. It needs players who are
    // friends with the bot.
    let describe: Describe<Value> =
        |account| ("user steam server", json!({ "steam32Id": account }));
    on(service, socket, "getUserSteamServer", Some(describe), async |service, account| {
        let server = service.find_server(&account).await;
        let fields = json!({ "result": server, "steam32Id": account });
        log::info("[STEAM] Got user steam server", fields);
        Ok(Answer::Json(server.into()))
    });

    on(service, socket, "getRealTimeStats", None, async |service, data: Value| {
        service.realtime.get(Request::read(&data)).await.map(Answer::Document)
    });

    on(service, socket, "getMatchMinimalDetails", None, async |service, data: Value| {
        let match_id = match &data["match_id"] {
            Value::String(id) => id.parse().ok(),
            id => id.as_u64(),
        };
        let request = MatchesMinimalRequest { match_ids: match_id.into_iter().collect() };
        let answer = service.steam.ask(gcmsg::MATCHES_MINIMAL, &request).await;
        let matches: MatchesMinimal = answer.ok_or("Not connected to Dota 2 GC")?;
        Ok(Answer::json(&matches))
    });
}

impl Service {
    /// Asks until the player is in a match that can be watched.
    async fn find_server(&self, account: &Value) -> String {
        let account = match account {
            Value::String(id) => id.parse().unwrap_or(0),
            id => account_id(id).unwrap_or(0),
        };
        let request = SpectateFriend { steam_id: Some(steam_id(account)) };
        let mut attempt = 1;
        loop {
            let answer = self.steam.ask(gcmsg::SPECTATE_FRIEND, &request).await;
            let server = answer.and_then(|answer: SpectateFriendResponse| answer.server_steam_id);
            if let Some(server) = server {
                return server.to_string();
            }
            sleep(retry_delay(attempt)).await;
            attempt += 1;
        }
    }
}

enum Answer {
    Array(Vec<Bson>),
    Document(Arc<mongodb::bson::Document>),
    Json(Value),
}

impl Answer {
    fn json(answer: &impl Serialize) -> Self {
        Self::Json(serde_json::to_value(answer).unwrap_or_default())
    }
}

impl Serialize for Answer {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Array(cards) => ArrayReply(cards).serialize(serializer),
            Self::Document(document) => DocumentReply(document).serialize(serializer),
            Self::Json(value) => value.serialize(serializer),
        }
    }
}

/// Answers a request, with an error if there is no Game Coordinator or it takes too long.
fn on<D, H, F>(
    service: &Arc<Service>,
    socket: &SocketRef,
    name: &'static str,
    describe: Option<Describe<D>>,
    handle: H,
) where
    D: serde::de::DeserializeOwned + Default + Send + Sync + 'static,
    H: Fn(Arc<Service>, D) -> F + Clone + Send + Sync + 'static,
    F: Future<Output = Result<Answer, String>> + Send + 'static,
{
    let service = Arc::clone(service);
    socket.on(name, move |TryData(data): TryData<D>, ack: AckSender| {
        let (service, handle) = (Arc::clone(&service), handle.clone());
        async move {
            let data = data.unwrap_or_default();
            let description = describe.map(|describe| describe(&data));
            let answer = if service.steam.link() == Link::Down {
                Err(NOT_CONNECTED.to_owned())
            } else {
                timeout(ANSWER_WITHIN, handle(service, data))
                    .await
                    .unwrap_or_else(|_| Err("Operation timed out".to_owned()))
            };
            if let (Err(error), Some((what, mut fields))) = (&answer, description) {
                if error == NOT_CONNECTED {
                    let message = format!("[STEAM] Error getting {what}, not connected to steam");
                    log::error(&message, fields);
                } else {
                    fields["error"] = error.as_str().into();
                    log::error(&format!("[STEAM] Error getting {what}"), fields);
                }
            }
            // Only fails if the client is gone.
            let _ = match answer {
                Ok(answer) => ack.send(&(Value::Null, answer)),
                Err(error) => ack.send(&(error, Value::Null)),
            };
        }
    });
}
