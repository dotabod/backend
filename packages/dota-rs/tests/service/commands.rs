//! Chat messages through the whole application, with every other service replaced by a local one.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::to_bytes;
use axum::extract::Request;
use axum::Router;
use dotabod_common::i18n::I18n;
use dotabod_common::twitch;
use dotabod_dota::accounts::Who;
use dotabod_dota::app::App;
use dotabod_dota::channel::Channel;
use dotabod_dota::commands::run::Commands;
use dotabod_dota::commands::song::Moderator;
use dotabod_dota::config::Config;
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::time::{sleep, timeout, Instant};

use crate::database::{self, Shared};
use crate::redis::{FakeRedis, TIMING};
use crate::wiring::{socket_server, Sent};

const STREAMER: &str = "7";
const BOT: &str = "1";

struct Stars;

impl Moderator for Stars {
    async fn moderate(&self, text: &str) -> Option<String> {
        Some(text.replace("slur", "***"))
    }
}

type Calls = Arc<Mutex<Vec<Value>>>;

struct Bench {
    app: Arc<App>,
    commands: Arc<Commands<Stars>>,
    tables: Shared,
    redis: Arc<FakeRedis>,
    /// What twitch-chat was sent.
    chat: Sent,
    /// The requests to Twitch.
    twitch: Calls,
}

/// Every channel is in subscriber mode.
async fn twitch_server(sent: &Calls) -> String {
    let sent = Arc::clone(sent);
    let app = Router::new().fallback(async move |request: Request| {
        let line = format!("{} {}", request.method(), request.uri().path());
        let body = to_bytes(request.into_body(), 10_000).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        sent.lock().unwrap().push(json!([line, body]));
        json!({ "data": [{ "emote_mode": false, "subscriber_mode": true }] }).to_string()
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    address
}

impl Bench {
    async fn new(settings: Value) -> Self {
        let (redis, redis_url) = FakeRedis::listen().await;
        let (tables, database_url) = database::listen().await;
        let (chat, twitch, other) = (Sent::default(), Calls::default(), Sent::default());
        let twitch_url = twitch_server(&twitch).await;
        let config = Config {
            is_dev: true,
            database_url,
            database_secret: "secret".to_owned(),
            redis_url,
            redis_timing: TIMING,
            mongo_url: "mongodb://127.0.0.1:1".to_owned(),
            steam_url: socket_server(&other).await.0,
            chat_url: socket_server(&chat).await.0,
            events_url: socket_server(&other).await.0,
            vision: None,
            deepl: None,
            patch_url: None,
            reads_game_clips: false,
            locales: "unused".into(),
            twitch: twitch::Config {
                client_id: "client".to_owned(),
                client_secret: "secret".to_owned(),
                bot_id: BOT.to_owned(),
                conduit_id: None,
                extension_client_id: String::new(),
                extension_secret: String::new(),
                api_url: twitch_url.clone(),
                auth_url: twitch_url.clone(),
                gql_url: twitch_url,
            },
        };
        {
            let mut tables = tables.lock().unwrap();
            tables.insert("admin", [json!({ "role": "admin", "users": { "name": "TheAdmin" } })]);
            tables.insert(
                "accounts",
                [
                    json!({ "provider": "twitch", "providerAccountId": STREAMER, "userId": "a" }),
                    json!({
                        "access_token": "token", "expires_in": 14_000,
                        "obtainment_timestamp": Timestamp::now().to_string(),
                        "provider": "twitch", "providerAccountId": BOT,
                        "refresh_token": "refresh", "requires_refresh": false,
                        "scope": "moderator:manage:banned_users moderator:manage:chat_settings"
                    }),
                ],
            );
            tables.insert(
                "users",
                [json!({
                    "Account": {
                        "providerAccountId": STREAMER, "requires_refresh": false,
                        "scope": "channel:bot"
                    },
                    "SteamAccount": [], "banned_at": null, "beta_tester": false, "id": "a",
                    "locale": "en", "mmr": 5000, "name": "Anna", "settings": settings,
                    "steam32Id": 777, "stream_online": true, "stream_start_date": null,
                    "subscriptions": [
                        { "id": "s", "isGift": false, "status": "ACTIVE", "tier": "PRO" }
                    ]
                })],
            );
        }
        let english = include_str!("../../../dota/locales/en/translation.json");
        let english: Value = serde_json::from_str(english).unwrap();
        let translations = I18n::new(json!({ "en": english }).as_object().unwrap());
        let (app, _inputs) = App::start(config, translations).await.unwrap();
        let commands = Commands::start(Arc::clone(&app), Stars).await;
        Self { app, commands, tables, redis, chat, twitch }
    }

    async fn channel(&self) -> Arc<Channel> {
        self.app.find(Who::TwitchId(STREAMER)).await.unwrap()
    }

    async fn write(&self, user: &str, role: &str, text: &str) {
        let info = json!({
            "isBroadcaster": role == "broadcaster", "isMod": role == "mod",
            "isSubscriber": role == "subscriber", "userId": format!("{user}-id")
        });
        let details = json!({
            "channelId": STREAMER, "commandMessageId": "m2", "messageId": "m1", "userInfo": info
        });
        self.commands.message(vec![json!("anna"), json!(user), json!(text), details]).await;
    }

    /// Waits for this many messages to twitch-chat, and checks that no more follow.
    async fn said(&self, count: usize) -> Vec<Value> {
        let enough = async {
            while self.chat.lock().unwrap().len() < count {
                sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(Duration::from_secs(5), enough).await.expect("enough messages");
        sleep(Duration::from_millis(50)).await;
        let said = std::mem::take(&mut *self.chat.lock().unwrap());
        assert_eq!(said.len(), count, "{said:?}");
        let read = |line: &String| {
            let (name, args) = line.split_once(' ').unwrap();
            json!([name, serde_json::from_str::<Value>(args).unwrap()])
        };
        said.iter().map(read).collect()
    }

    fn twitch_calls(&self) -> Vec<Value> {
        std::mem::take(&mut *self.twitch.lock().unwrap())
    }

    /// The rows written to a table since the last call.
    fn writes(&self, table: &str) -> Vec<Value> {
        let writes = std::mem::take(&mut self.tables.lock().unwrap().writes);
        writes.into_iter().filter(|write| write.1 == table).map(|write| write.3).collect()
    }
}

/// A line that replies to the viewer.
fn reply(text: &str) -> Value {
    json!(["say", [STREAMER, text, "m1", "m2", 0]])
}

#[tokio::test]
async fn answers_in_the_thread_of_the_viewer() {
    let bench = Bench::new(json!([])).await;
    bench.write("viewer", "", "!ping").await;
    assert_eq!(bench.said(1).await, [reply("Pong EZ Clap")]);
    bench.write("viewer", "", "!ping").await;
    bench.write("viewer", "", "hello !ping").await;
    bench.write("viewer", "", "!refresh").await;
    bench.said(0).await;
    bench.write("viewer", "", "!match").await;
    assert_eq!(bench.said(1).await, [reply("No current match ID was found.")]);
}

#[tokio::test]
async fn replies_only_with_the_first_line_and_adds_a_suggestion_to_it() {
    let bench = Bench::new(json!([])).await;
    let now = Timestamp::now().to_string();
    let games = (1..=30).map(|game| {
        json!({
            "created_at": now, "hero_name": format!("npc_dota_hero_some_test_hero_{game}"),
            "id": format!("{game:02}"), "userId": "a", "won": true
        })
    });
    bench.tables.lock().unwrap().insert("matches", games);
    bench.write("theadmin", "", "!today").await;
    let said = bench.said(2).await;
    assert_eq!((&said[0][1][2], &said[0][1][4]), (&json!("m1"), &json!(0)));
    assert_eq!((&said[1][1][2], &said[1][1][4]), (&Value::Null, &json!(1)));
    assert_eq!((&said[0][1][3], &said[1][1][3]), (&json!("m2"), &json!("m2")));
    assert!(said[1][1][1].as_str().unwrap().ends_with(" · 30W 0L (30 games)"));

    for _ in 0..3 {
        bench.write("theadmin", "", "!opendota").await;
    }
    let said = bench.said(3).await;
    assert_eq!(said[1], reply("Here's Anna: dotabod.com/anna"));
    assert_eq!(said[2], reply("Here's Anna: dotabod.com/anna · Also try !mmr"));
}

#[tokio::test]
async fn stays_silent_while_disabled_until_a_moderator_enables_it() {
    let bench = Bench::new(json!([{ "key": "commandDisable", "value": true }])).await;
    bench.write("m", "mod", "!ping").await;
    bench.write("m", "mod", "!enable").await;
    bench.said(0).await;
    let settings = bench.writes("settings");
    assert!(settings.iter().any(|row| row.to_string().contains("false")), "{settings:?}");
}

#[tokio::test]
async fn stores_what_moderators_change() {
    let bench = Bench::new(json!([])).await;
    bench.write("m", "mod", "!setdelay 5").await;
    assert_eq!(bench.said(1).await, [reply("Setting stream delay to: 5 seconds")]);
    let settings = bench.writes("settings");
    let row = &settings[0];
    assert_eq!((&row["key"], &row["value"]), (&json!("streamDelay"), &json!(5000)));
    assert_eq!(row["userId"], "a");

    bench.write("m", "mod", "!resetwl").await;
    assert_eq!(bench.said(2).await[0], reply("Refreshing overlay..."));
    let row = &bench.writes("settings")[0];
    assert_eq!(row["key"], "wlResetAt");
    // Applied at once, before the database reports the change.
    let streamer = bench.channel().await.view().streamer;
    assert_eq!(streamer.settings.stored("wlResetAt"), Some(&row["value"]));
}

#[tokio::test]
async fn times_out_viewers_below_the_required_rank() {
    let rank = json!({ "enabled": true, "minimumRank": "Legend", "minimumRankTier": 50 });
    let bench = Bench::new(json!([{ "key": "rankOnly", "value": rank }])).await;
    bench
        .tables
        .lock()
        .unwrap()
        .insert("users", [json!({ "id": "p", "name": "pro", "steam32Id": 5 })]);
    bench.write("viewer", "", "hi").await;
    let calls = bench.twitch_calls();
    assert_eq!(calls[0][0], "POST /moderation/bans");
    let ban = &calls[0][1]["data"];
    assert_eq!((&ban["duration"], &ban["user_id"]), (&json!(30), &json!("viewer-id")));
    let said = bench.said(1).await;
    let text = said[0][1][1].as_str().unwrap();
    assert!(text.starts_with("@viewer - Your message was deleted"), "{text}");
    assert_eq!(said[0], json!(["say", [STREAMER, text, null]]));

    bench.write("other", "", "!ping").await;
    assert_eq!(bench.twitch_calls().len(), 1);
    bench.said(0).await;
    bench.write("m", "mod", "!ping").await;
    assert!(bench.twitch_calls().is_empty());
    bench.said(1).await;
}

#[tokio::test]
async fn lets_one_viewer_into_a_subscriber_only_chat() {
    let bench = Bench::new(json!([])).await;
    bench.write("m", "mod", "!pleb").await;
    let open = json!({ "emote_mode": false, "subscriber_mode": false });
    assert_eq!(bench.twitch_calls()[1], json!(["PATCH /chat/settings", open]));
    assert_eq!(bench.said(1).await[0][1][1], "One pleb IN 👇");

    bench.write("sub", "subscriber", "hi").await;
    assert!(bench.twitch_calls().is_empty());
    bench.write("viewer", "", "!ping").await;
    let closed = json!({ "emote_mode": false, "subscriber_mode": true });
    assert_eq!(bench.twitch_calls(), [json!(["PATCH /chat/settings", closed])]);
    let text = "viewer EZ Clap nice job pleb";
    assert_eq!(bench.said(1).await, [json!(["say", [STREAMER, text, null]])]);
}

#[tokio::test]
async fn reads_the_timers_from_redis() {
    let bench = Bench::new(json!([])).await;
    let packet = json!({
        "hero": { "id": 1, "name": "npc_dota_hero_antimage" },
        "map": { "customgamename": "", "matchid": "77" }, "player": { "activity": "playing" }
    });
    let packet = packet.as_object().unwrap().clone();
    bench.channel().await.update(|state| state.session.receive(packet, Instant::now(), true));
    bench.write("viewer", "", "!rosh").await;
    assert_eq!(bench.said(1).await, [reply("Roshan is currently alive Happi")]);

    let roshan = json!({
        "count": 1, "maxDate": "2126-01-01T00:00:00.000Z", "maxS": 660, "maxTime": "21:00",
        "minDate": "2125-01-01T00:00:00.000Z", "minS": 480, "minTime": "18:00"
    });
    bench.redis.data.lock().unwrap().insert("a:roshan".to_owned(), roshan.to_string());
    bench.write("theadmin", "", "!roshan").await;
    let said = bench.said(1).await;
    assert!(said[0][1][1].as_str().unwrap().contains("18:00"), "{said:?}");
}

#[tokio::test]
async fn answers_admins_privately() {
    let bench = Bench::new(json!([])).await;
    bench.write("m", "broadcaster", "!test user").await;
    bench.said(0).await;
    bench.write("TheAdmin", "", "!test subscription").await;
    let expected = r#"{"id":"s","tier":"PRO","status":"ACTIVE","isGift":false}"#;
    assert_eq!(bench.said(1).await, [json!(["whisper", ["TheAdmin-id", expected]])]);
}

#[tokio::test]
async fn runs_the_chosen_commands_when_a_match_starts() {
    let keys = json!(["commandWinProbability", "commandNope"]);
    let bench = Bench::new(json!([{ "key": "autoCommandsOnMatchStart", "value": keys }])).await;
    let channel = bench.channel().await;
    bench.commands.run_automatic(&channel).await;
    assert_eq!(bench.said(1).await, [json!(["say", [STREAMER, "Game was not found", ""]])]);
}

#[tokio::test]
async fn ignores_channels_it_does_not_know() {
    let bench = Bench::new(json!([])).await;
    let details = json!({ "channelId": "999", "messageId": "m", "userInfo": { "userId": "u" } });
    let args = vec![json!("nobody"), json!("viewer"), json!("!ping"), details];
    bench.commands.message(args).await;
    bench.commands.message(vec![json!("nobody")]).await;
    bench.said(0).await;
}

fn text(said: &Value) -> &str {
    said[1][1].as_str().unwrap()
}

#[tokio::test]
async fn describes_ranks() {
    let bench = Bench::new(json!([])).await;
    bench.write("theadmin", "", "!mmr").await;
    let said = bench.said(1).await;
    assert!(text(&said[0]).starts_with("5000 · Divine☆2 · "), "{said:?}");
    assert_eq!(said[0][1][2], "m1");

    bench.write("theadmin", "", "!mmr @Slurry").await;
    let said = bench.said(1).await;
    assert!(text(&said[0]).contains("***ry") && !text(&said[0]).contains("slur"), "{said:?}");
    assert_eq!(said[0][1][2], Value::Null, "an unknown viewer gets no reply");

    let account = json!({ "leaderboard_rank": 42, "mmr": 9000, "steam32Id": 777, "userId": "a" });
    bench.tables.lock().unwrap().insert("steam_accounts", [account]);
    bench.write("theadmin", "", "!rank anna").await;
    assert_eq!(bench.said(1).await, [reply("@anna's rank is Immortal #42")]);
}

#[tokio::test]
async fn sets_the_mmr_and_tells_chat() {
    let bench = Bench::new(json!([])).await;
    let account = json!({ "id": "s", "mmr": 5000, "steam32Id": 777, "userId": "a" });
    bench.tables.lock().unwrap().insert("steam_accounts", [account]);
    bench.write("m", "mod", "!setmmr 4200").await;
    // twitch-chat needs the ID of the command to drop repeated answers.
    let line = |text: &str| json!(["say", [STREAMER, text, null, "m2", 0]]);
    assert_eq!(bench.said(1).await, [line("Updated MMR to 4200")]);
    assert_eq!(bench.tables.lock().unwrap().row("steam_accounts", "s")["mmr"], 4200);
    assert_eq!(bench.channel().await.view().streamer.mmr, 4200.0);

    bench.write("m", "mod", "!setmmr 4200").await;
    let unchanged = bench.said(1).await;
    assert_eq!(unchanged, [line(text(&unchanged[0]))]);
    // As much as one match gives, so chat hears it after the stream delay.
    bench.write("m", "mod", "!setmmr 4225").await;
    assert_eq!(bench.said(1).await, [line("Updated MMR to 4225")]);
}

#[tokio::test]
async fn reports_the_record_and_the_connections() {
    let bench = Bench::new(json!([])).await;
    bench.write("viewer", "", "!wl").await;
    assert_eq!(bench.said(1).await, [reply("0 W - 0 L · This stream")]);
    bench.write("viewer", "", "!count").await;
    let expected =
        "1 streamer connected to Dotabod GSI · No one connected to the overlay right now";
    assert_eq!(bench.said(1).await, [reply(expected)]);
}

#[tokio::test]
async fn limits_chat_to_moderators_and_back() {
    let bench = Bench::new(json!([])).await;
    for modes in [true, false] {
        bench.write("m", "mod", "!modsonly").await;
        let settings = json!({ "emote_mode": modes, "subscriber_mode": modes });
        assert_eq!(bench.twitch_calls(), [json!(["PATCH /chat/settings", settings])]);
        assert_eq!(bench.said(1).await[0][1][2], "m1");
    }
}

#[tokio::test]
async fn rejects_a_match_id_that_is_no_number() {
    let bench = Bench::new(json!([])).await;
    bench.write("m", "mod", "!won notamatch").await;
    let said = bench.said(1).await;
    assert_eq!(text(&said[0]), "Match notamatch not found in current stream PauseChamp");
}
