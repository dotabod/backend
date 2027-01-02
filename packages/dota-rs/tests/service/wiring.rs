//! The whole application state with every other service replaced by a local one.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use dotabod_common::i18n::I18n;
use dotabod_common::{time, twitch};
use dotabod_dota::accounts::Who;
use dotabod_dota::app::{App, Inputs};
use dotabod_dota::commands::run::Commands;
use dotabod_dota::commands::song::Moderator;
use dotabod_dota::config::Config;
use dotabod_dota::http::Site;
use dotabod_dota::overlay_socket::{Client, Service as _};
use dotabod_dota::service::Service;
use dotabod_dota::watcher::Streamers;
use dotabod_dota::{inputs, jobs};
use jiff::{SignedDuration, Timestamp};
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use socketioxide::extract::{Data, Event, SocketRef};
use socketioxide::SocketIo;
use tokio::sync::mpsc::unbounded_channel;
use tokio::time::{sleep, timeout, Instant};

use crate::database::{self, Shared};
use crate::redis::{FakeRedis, TIMING};
use crate::stage::Stage;

pub type Sent = Arc<Mutex<Vec<String>>>;

struct Unfiltered;

impl Moderator for Unfiltered {
    async fn moderate(&self, text: &str) -> Option<String> {
        Some(text.to_owned())
    }
}

struct Bench {
    app: Arc<App>,
    service: Arc<Service>,
    tables: Shared,
    sent: Sent,
    chat: SocketIo,
    _redis: Arc<FakeRedis>,
}

/// Every argument of an event, however many there are.
struct Arguments(Vec<Value>);

impl<'de> Deserialize<'de> for Arguments {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reader;
        impl<'de> Visitor<'de> for Reader {
            type Value = Arguments;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("arguments")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Arguments, A::Error> {
                let mut arguments = Vec::new();
                while let Some(argument) = list.next_element()? {
                    arguments.push(argument);
                }
                Ok(Arguments(arguments))
            }
        }
        deserializer.deserialize_tuple(5, Reader)
    }
}

/// Records what a service was sent as `name arguments`.
pub async fn socket_server(sent: &Sent) -> (String, SocketIo) {
    let (layer, io) = SocketIo::new_layer();
    let sent = Arc::clone(sent);
    io.ns("/", async move |socket: SocketRef| {
        for name in ["say", "whisper"] {
            let lines = Arc::clone(&sent);
            socket.on(name, async move |Data(Arguments(args)): Data<Arguments>| {
                lines.lock().unwrap().push(format!("{name} {}", json!(args)));
            });
        }
        socket.on_fallback(async move |Event(name): Event, Data(argument): Data<Value>| {
            sent.lock().unwrap().push(format!("{name} {argument}"));
        });
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, Router::new().layer(layer)).await });
    (address, io)
}

fn user(token: &str, online: bool) -> Value {
    json!({
        "Account": { "providerAccountId": "7", "requires_refresh": false, "scope": "channel:bot" },
        "SteamAccount": [], "banned_at": null, "beta_tester": false, "id": token, "locale": "en",
        "mmr": 5000, "name": "Anna", "settings": [], "steam32Id": 777, "stream_online": online,
        "stream_start_date": null,
        "subscriptions": [{ "id": "s", "isGift": false, "status": "ACTIVE", "tier": "PRO" }]
    })
}

impl Bench {
    async fn new() -> Self {
        let (redis, redis_url) = FakeRedis::listen().await;
        let (tables, database_url) = database::listen().await;
        let sent = Sent::default();
        let (steam_url, _) = socket_server(&sent).await;
        let (chat_url, chat) = socket_server(&sent).await;
        let (events_url, _) = socket_server(&sent).await;
        let nowhere = "http://127.0.0.1:1".to_owned();
        let config = Config {
            is_dev: true,
            database_url,
            database_secret: "secret".to_owned(),
            redis_url,
            redis_timing: TIMING,
            mongo_url: "mongodb://127.0.0.1:1".to_owned(),
            steam_url,
            chat_url,
            events_url,
            vision: None,
            deepl: None,
            patch_url: Some(nowhere.clone()),
            reads_game_clips: false,
            locales: "unused".into(),
            twitch: twitch::Config {
                client_id: "client".to_owned(),
                client_secret: "secret".to_owned(),
                bot_id: "1".to_owned(),
                conduit_id: None,
                extension_client_id: String::new(),
                extension_secret: String::new(),
                api_url: nowhere.clone(),
                auth_url: nowhere.clone(),
                gql_url: nowhere,
            },
        };
        let english = json!({ "en": {
            "bets": { "unresolvedReminder": "Resolve {{count}}: {{- matchList}}" },
            "ping": "Pong",
            "dotapatch": { "newPatch": "Patch {{version}}" },
            "toggle_disabled": "Off", "toggle_enabled": "On"
        } });
        let (app, inputs) =
            App::start(config, I18n::new(english.as_object().unwrap())).await.unwrap();
        let commands = Commands::start(Arc::clone(&app), Unfiltered).await;
        let Inputs { steam, chat: messages, events, matches, .. } = inputs;
        inputs::listen(&app, commands, steam, messages, events, matches);
        tables.lock().unwrap().insert("users", [user("a", false)]);
        let accounts = [json!({ "provider": "twitch", "providerAccountId": "7", "userId": "a" })];
        tables.lock().unwrap().insert("accounts", accounts);
        let service = Service::new(Arc::clone(&app));
        Self { app, service, tables, sent, chat, _redis: redis }
    }

    /// Loads the streamer and has their stream start.
    async fn go_live(&self) {
        let channel = self.app.find(Who::Token("a")).await.unwrap();
        channel.update(|state| state.set_online(true, Instant::now()));
    }

    /// Waits for this many messages to the other services, and checks that no more follow.
    async fn sent(&self, count: usize) -> Vec<String> {
        let enough = async {
            while self.sent.lock().unwrap().len() < count {
                sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(Duration::from_secs(5), enough).await.expect("enough messages");
        sleep(Duration::from_millis(50)).await;
        let mut sent = std::mem::take(&mut *self.sent.lock().unwrap());
        sent.sort();
        sent
    }
}

#[tokio::test]
async fn turns_the_bot_off_and_on_for_a_user_who_is_not_loaded() {
    let bench = Bench::new().await;
    bench.service.toggle("a", true).await;
    bench.service.toggle("a", true).await;
    assert_eq!(bench.sent(1).await, [r#"say ["7","Off",null]"#]);
    assert!(bench.app.channels.get(Who::Token("a")).unwrap().view().disabled);
    bench.service.toggle("a", false).await;
    assert_eq!(bench.sent(2).await, [r#"enable "7""#, r#"say ["7","On",null]"#]);
    bench.service.toggle("nobody", true).await;
    assert!(bench.sent(0).await.is_empty());
}

#[tokio::test]
async fn finds_users_for_overlays_and_routes() {
    let bench = Bench::new().await;
    let expected = Some(Client { token: "a".to_owned(), twitch_id: "7".to_owned() });
    assert_eq!(bench.service.find(Who::Token("a")).await, expected);
    assert_eq!(bench.service.find(Who::TwitchId("7")).await, expected);
    assert_eq!(bench.service.find(Who::Token("b")).await, None);
    assert_eq!(bench.service.twitch_id("a").await.as_deref(), Some("7"));
    assert_eq!(bench.service.twitch_id("b").await, None);
    assert_eq!(bench.service.tooltips("7").await.unwrap(), None);
    bench.service.resubscribe("7");
    assert_eq!(bench.sent(1).await, [r#"resubscribe "7""#]);
}

#[tokio::test]
async fn announces_a_patch_in_live_channels_only() {
    let bench = Bench::new().await;
    bench.app.find(Who::Token("a")).await.unwrap();
    jobs::announce_patch(&bench.app, "7.41");
    sleep(Duration::from_millis(1100)).await;
    assert!(bench.sent(0).await.is_empty());
    bench.go_live().await;
    jobs::announce_patch(&bench.app, "7.41");
    assert_eq!(bench.sent(1).await, [r#"say ["7","Patch 7.41",null]"#]);
}

#[tokio::test]
async fn reminds_moderators_once_and_only_if_they_can_read_it() {
    let bench = Bench::new().await;
    let at = |minutes| time::iso(Timestamp::now() - SignedDuration::from_mins(minutes));
    bench.tables.lock().unwrap().insert(
        "matches",
        [json!({
            "created_at": at(60), "hero_name": "npc_dota_hero_lion", "id": "m", "matchId": "5",
            "updated_at": at(20), "userId": "a", "won": null
        })],
    );
    bench.go_live().await;
    let mute = |muted: bool| {
        bench.service.edit("a", |streamer| streamer.update_setting("chatter", json!(!muted)));
    };
    mute(true);
    jobs::remind(&bench.app).await;
    assert!(bench.sent(0).await.is_empty());
    mute(false);
    jobs::remind(&bench.app).await;
    jobs::remind(&bench.app).await;
    assert_eq!(bench.sent(1).await, [r#"say ["7","Resolve 1: 5 (Lion, ~20m ago)",null]"#]);
}

#[tokio::test]
async fn an_overlay_waits_for_a_lookup_that_is_already_running() {
    let bench = Bench::new().await;
    let reads = || bench.tables.lock().unwrap().reads;
    let before = reads();
    let find = || bench.service.find(Who::Token("a"));
    let (first, second) = tokio::join!(find(), find());
    assert!(first.is_some() && first == second);
    assert_eq!(reads() - before, 1);
}

#[tokio::test]
async fn a_failed_lookup_blocks_a_user_only_briefly() {
    let bench = Bench::new().await;
    bench.tables.lock().unwrap().failures.push((500, ""));
    assert_eq!(bench.service.find(Who::Token("a")).await, None);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(5 * 60)).await;
    tokio::time::resume();
    assert!(bench.service.find(Who::Token("a")).await.is_some());
}

#[tokio::test]
async fn answers_a_command_from_chat() {
    let bench = Bench::new().await;
    bench.go_live().await;
    while !bench.app.chat.is_connected() {
        sleep(Duration::from_millis(5)).await;
    }
    let details = json!({
        "channelId": "7", "messageId": "m1",
        "userInfo": { "isBroadcaster": false, "isMod": false, "isSubscriber": false, "userId": "9" }
    });
    for text in ["hello", "!ping"] {
        bench.chat.emit("msg", &("anna", "viewer", text, &details)).await.unwrap();
    }
    assert_eq!(bench.sent(1).await, [r#"say ["7","Pong","m1","m1",0]"#]);
}

#[tokio::test]
async fn a_match_start_runs_the_commands_the_streamer_chose() {
    let chosen = json!(["unknown", "commandItems"]);
    let settings = json!([{ "key": "autoCommandsOnMatchStart", "value": chosen }]);
    let mut stage = Stage::with(json!({ "settings": settings })).await;
    let commands = Commands::start(Arc::clone(&stage.app), Unfiltered).await;
    let nothing = || unbounded_channel().1;
    let matches = std::mem::replace(&mut stage.matches, unbounded_channel().1);
    inputs::listen(&stage.app, commands, nothing(), nothing(), nothing(), matches);
    // The second packet belongs to the same match, so it must not run them again.
    let answer = "On Oct 9, 2025, Valve disabled player data in live matches.";
    for expected in [&[answer][..], &[]] {
        stage.send("7", json!({})).await;
        sleep(Duration::from_millis(600)).await;
        let mut lines = stage.chat();
        lines.retain(|line| !line.starts_with("Match data found"));
        assert_eq!(lines, expected);
    }
}
