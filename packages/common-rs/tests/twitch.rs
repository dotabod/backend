//! Runs the real client against a small server that plays Twitch and the database.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{Response, StatusCode};
use axum::Router;
use dotabod_common::database::Database;
use dotabod_common::twitch::{ChatMessage, ChatSettings, Config, Error, Twitch};
use futures_util::{stream, StreamExt};
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::yield_now;
use tokio::time::sleep;

const STREAMER: &str = "40754777";

#[derive(Default)]
struct Fake {
    /// The row of every account. `Null` means there is none.
    account: Value,
    /// Answers for the next requests to the API, then for the token endpoint.
    api: VecDeque<Reply>,
    auth: VecDeque<Reply>,
    /// `METHOD path?query token body` of every request to the API.
    calls: Vec<String>,
    refreshes: usize,
    app_tokens: usize,
    lookups: usize,
    updates: Vec<Value>,
}

struct Reply {
    status: u16,
    body: String,
    headers: Vec<(&'static str, String)>,
    /// Promises more than it sends, so that reading the answer fails.
    cut_off: bool,
}

fn reply(status: u16, body: &Value) -> Reply {
    Reply { status, body: body.to_string(), headers: vec![], cut_off: false }
}

type Shared = Arc<Mutex<Fake>>;

async fn answer(State(fake): State<Shared>, request: Request) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let body = String::from_utf8(to_bytes(body, 100_000).await.unwrap().to_vec()).unwrap();
    let uri = parts.uri.to_string();
    let mut fake = fake.lock().unwrap();
    let reply = if let Some(uri) = uri.strip_prefix("/helix/") {
        let header = |name: &str| parts.headers.get(name).map_or("", |it| it.to_str().unwrap());
        let token = header("authorization");
        // The website has its own client ID and way to send the token.
        assert_eq!((header("client-id") == "client"), uri != "gql");
        let token = token.strip_prefix("Bearer ").unwrap_or(token);
        fake.calls.push(format!("{} {uri} {token} {body}", parts.method).trim_end().to_owned());
        fake.api.pop_front().unwrap_or_else(|| reply(200, &json!({ "data": [] })))
    } else if uri.starts_with("/auth/token") {
        assert!(uri.contains("client_id=client&client_secret=hidden"));
        let refresh = uri.contains("grant_type=refresh_token");
        let count = if refresh {
            fake.refreshes += 1;
            fake.refreshes
        } else {
            fake.app_tokens += 1;
            fake.app_tokens
        };
        let granted = if refresh {
            json!({
                "access_token": format!("fresh-{count}"),
                "expires_in": 14_000,
                "refresh_token": format!("refresh-{count}"),
                "scope": ["channel:read:predictions", "channel:manage:predictions"]
            })
        } else {
            json!({ "access_token": format!("app-{count}"), "expires_in": 5_000_000 })
        };
        fake.auth.pop_front().unwrap_or_else(|| reply(200, &granted))
    } else if parts.method == "PATCH" {
        let mut update: Value = serde_json::from_str(&body).unwrap();
        update["to"] = uri.into();
        fake.updates.push(update);
        reply(200, &json!([{}]))
    } else {
        fake.lookups += 1;
        let rows = if fake.account.is_null() { json!([]) } else { json!([fake.account]) };
        reply(200, &rows)
    };
    let mut response = Response::builder().status(StatusCode::from_u16(reply.status).unwrap());
    for (name, value) in reply.headers {
        response = response.header(name, value);
    }
    if reply.cut_off {
        let parts = stream::iter([Ok(reply.body), Err(io::Error::other("the connection broke"))]);
        // Lets the first part out before the connection breaks.
        let parts = parts.then(async |part| {
            if part.is_err() {
                sleep(Duration::from_millis(20)).await;
            }
            part
        });
        return response.body(Body::from_stream(parts)).unwrap();
    }
    response.body(Body::from(reply.body)).unwrap()
}

fn account() -> Value {
    json!({
        "access_token": "stored",
        "expires_in": 14_000,
        "obtainment_timestamp": Timestamp::now().to_string(),
        "refresh_token": "stored refresh",
        "requires_refresh": false,
        "scope": "channel:bot channel:read:predictions channel:manage:predictions clips:edit \
            channel:manage:broadcast channel:manage:moderators moderator:read:followers \
            moderator:manage:banned_users moderator:manage:chat_settings user:manage:whispers"
    })
}

async fn start() -> (Arc<Twitch>, Shared) {
    let fake = Shared::default();
    fake.lock().unwrap().account = account();
    let app = Router::new().fallback(answer).with_state(Arc::clone(&fake));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let config = Config {
        client_id: "client".to_owned(),
        client_secret: "hidden".to_owned(),
        bot_id: "99".to_owned(),
        conduit_id: None,
        extension_client_id: "client".to_owned(),
        extension_secret: "c2VjcmV0".to_owned(),
        api_url: format!("{url}/helix"),
        auth_url: format!("{url}/auth"),
        gql_url: format!("{url}/helix/gql"),
    };
    let database = Arc::new(Database::new(&url, "secret").unwrap());
    (Arc::new(Twitch::new(config, database).unwrap()), fake)
}

fn queue(fake: &Shared, replies: impl IntoIterator<Item = Reply>) {
    fake.lock().unwrap().api.extend(replies);
}

fn calls(fake: &Shared) -> Vec<String> {
    std::mem::take(&mut fake.lock().unwrap().calls)
}

fn refused(status: u16, message: &str) -> Reply {
    reply(status, &json!({ "error": "Error", "message": message, "status": status }))
}

/// Waits for a write that a request does not wait for.
async fn update(fake: &Shared) -> Value {
    loop {
        if let Some(update) = fake.lock().unwrap().updates.pop() {
            return update;
        }
        yield_now().await;
    }
}

#[tokio::test]
async fn sends_what_the_api_expects_as_the_streamer() {
    let (twitch, fake) = start().await;
    let prediction = json!({ "data": [{
        "id": "p1", "status": "LOCKED", "title": "Win?",
        "outcomes": [{ "id": "yes", "users": 3 }, { "id": "no", "users": 0 }]
    }] });
    queue(
        &fake,
        [
            reply(200, &json!({ "data": [{ "id": "m" }] })),
            reply(200, &prediction),
            reply(200, &prediction),
            reply(200, &prediction),
            reply(200, &prediction),
            reply(202, &json!({ "data": [{ "id": "Clip", "edit_url": "" }] })),
            reply(200, &json!({ "data": [{ "followed_at": "2026-05-20T00:00:00Z" }] })),
            reply(204, &Value::Null),
        ],
    );
    twitch.create_marker(STREAMER, "Predictions opened").await.unwrap();
    let predictions = twitch.predictions(STREAMER, 10).await.unwrap();
    assert!(predictions[0].is_open());
    assert_eq!((predictions[0].outcomes[0].users, predictions[0].outcomes[1].users), (3, 0));
    twitch.create_prediction(STREAMER, "Win?", ["Yes", "No"], 240).await.unwrap();
    twitch.resolve_prediction(STREAMER, "p1", "yes").await.unwrap();
    twitch.cancel_prediction(STREAMER, "p1").await.unwrap();
    assert_eq!(twitch.create_clip(STREAMER, Some(60)).await.unwrap(), "Clip");
    let followed = twitch.followed_at(STREAMER, "7").await.unwrap();
    assert_eq!(followed, Some("2026-05-20T00:00:00Z".parse().unwrap()));
    twitch.add_moderator(STREAMER, "99").await.unwrap();
    assert_eq!(
        calls(&fake),
        [
            r#"POST streams/markers stored {"user_id":"40754777","description":"Predictions opened"}"#,
            "GET predictions?broadcaster_id=40754777&first=10 stored",
            r#"POST predictions stored {"broadcaster_id":"40754777","title":"Win?","outcomes":[{"title":"Yes"},{"title":"No"}],"prediction_window":240}"#,
            r#"PATCH predictions stored {"broadcaster_id":"40754777","id":"p1","status":"RESOLVED","winning_outcome_id":"yes"}"#,
            r#"PATCH predictions stored {"broadcaster_id":"40754777","id":"p1","status":"CANCELED"}"#,
            "POST clips?broadcaster_id=40754777&duration=60 stored",
            "GET channels/followers?broadcaster_id=40754777&user_id=7 stored",
            "POST moderation/moderators?broadcaster_id=40754777&user_id=99 stored",
        ]
    );
    assert_eq!(fake.lock().unwrap().lookups, 1);
}

#[tokio::test]
async fn sends_what_the_api_expects_as_the_bot_and_the_app() {
    let (twitch, fake) = start().await;
    let user = json!({ "data": [{
        "id": "7", "login": "cool", "display_name": "Cool", "created_at": "2016-12-14T20:32:28Z"
    }] });
    queue(
        &fake,
        [
            reply(200, &json!({ "data": [{}] })),
            reply(200, &json!({ "data": [{ "emote_mode": false, "subscriber_mode": true }] })),
            reply(200, &json!({ "data": [{}] })),
            reply(204, &Value::Null),
            reply(200, &user),
            reply(200, &user),
            reply(200, &json!({ "data": [] })),
            reply(200, &json!({ "data": [{ "duration": 29.9 }] })),
            reply(200, &json!({ "data": [{ "is_sent": true, "message_id": "m" }] })),
        ],
    );
    twitch.ban(STREAMER, "7", Some(30), "rank").await.unwrap();
    let settings = twitch.chat_settings(STREAMER).await.unwrap();
    assert_eq!(settings, ChatSettings { emote_only: false, subscriber_only: true });
    twitch.update_chat_settings(STREAMER, settings).await.unwrap();
    twitch.whisper("7", "hi").await.unwrap();
    assert_eq!(twitch.user_by_id("7").await.unwrap().unwrap().login, "cool");
    assert_eq!(twitch.user_by_login("cool").await.unwrap().unwrap().display_name, "Cool");
    assert_eq!(twitch.stream("7").await.unwrap(), None);
    assert!(twitch.clip("Clip").await.unwrap().unwrap().duration > 0.0);
    let message = ChatMessage { broadcaster_id: "7", message: "hi", reply_parent_message_id: None };
    assert_eq!(twitch.send_message(message).await.unwrap().status, 200);
    assert_eq!(
        calls(&fake),
        [
            r#"POST moderation/bans?broadcaster_id=40754777&moderator_id=99 stored {"data":{"reason":"rank","user_id":"7","duration":30}}"#,
            "GET chat/settings?broadcaster_id=40754777 stored",
            r#"PATCH chat/settings?broadcaster_id=40754777&moderator_id=99 stored {"emote_mode":false,"subscriber_mode":true}"#,
            r#"POST whispers?from_user_id=99&to_user_id=7 stored {"message":"hi"}"#,
            "GET users?id=7 app-1",
            "GET users?login=cool app-1",
            "GET streams?user_id=7 app-1",
            "GET clips?id=Clip app-1",
            r#"POST chat/messages app-1 {"broadcaster_id":"7","message":"hi","sender_id":"99"}"#,
        ]
    );
    assert_eq!(fake.lock().unwrap().app_tokens, 1);
}

#[tokio::test]
async fn refreshes_an_expired_token_once_for_overlapping_requests() {
    let (twitch, fake) = start().await;
    fake.lock().unwrap().account["obtainment_timestamp"] = "2026-01-01T00:00:00".into();
    let (one, two) = tokio::join!(twitch.predictions(STREAMER, 1), twitch.predictions(STREAMER, 1));
    one.and(two).unwrap();
    let request = "GET predictions?broadcaster_id=40754777&first=1 fresh-1";
    assert_eq!(calls(&fake), [request, request]);

    let saved = update(&fake).await;
    assert_eq!(saved["to"], "/rest/v1/accounts?providerAccountId=eq.40754777&provider=eq.twitch");
    assert_eq!(
        (&saved["access_token"], &saved["refresh_token"], &saved["expires_in"]),
        (&json!("fresh-1"), &json!("refresh-1"), &json!(14_000))
    );
    assert_eq!(saved["scope"], "channel:read:predictions channel:manage:predictions");
    assert_eq!(saved["requires_refresh"], false);
    let obtained: Timestamp = saved["obtainment_timestamp"].as_str().unwrap().parse().unwrap();
    assert_eq!(saved["expires_at"], obtained.as_second() + 14_000);
}

#[tokio::test]
async fn refreshes_a_token_that_twitch_rejects_and_tries_once_more() {
    let (twitch, fake) = start().await;
    queue(&fake, [refused(401, "Invalid OAuth token"), refused(401, "Invalid OAuth token")]);
    let error = twitch.predictions(STREAMER, 1).await.unwrap_err();
    assert_eq!(error, Error::Refused { status: 401, message: "Invalid OAuth token".to_owned() });
    let request = "GET predictions?broadcaster_id=40754777&first=1";
    assert_eq!(calls(&fake), [format!("{request} stored"), format!("{request} fresh-1")]);

    queue(&fake, [refused(401, "Invalid OAuth token")]);
    twitch.user_by_id("7").await.unwrap();
    assert_eq!(calls(&fake), ["GET users?id=7 app-1", "GET users?id=7 app-2"]);
}

#[tokio::test]
async fn remembers_a_rejected_refresh_token_until_the_user_signs_in_again() {
    let (twitch, fake) = start().await;
    fake.lock().unwrap().auth.push_back(refused(400, "Invalid refresh token"));
    queue(&fake, [refused(401, "Invalid OAuth token")]);
    let error = twitch.predictions(STREAMER, 1).await.unwrap_err();
    assert_eq!(error.message(), "Invalid refresh token");
    assert!(matches!(error, Error::RefreshRejected { status: 400, .. }));
    let saved = update(&fake).await;
    assert_eq!(saved["requires_refresh"], true);
    assert!(saved.get("access_token").is_none());

    calls(&fake);
    assert_eq!(twitch.predictions(STREAMER, 1).await, Err(Error::SignInRequired));
    assert!(calls(&fake).is_empty());

    twitch.reload(STREAMER).await.unwrap();
    twitch.predictions(STREAMER, 1).await.unwrap();
}

#[tokio::test]
async fn an_outage_of_the_token_service_counts_as_a_failed_refresh() {
    let (twitch, fake) = start().await;
    fake.lock().unwrap().auth.push_back(refused(503, "try later"));
    queue(&fake, [refused(401, "Invalid OAuth token")]);
    assert_eq!(twitch.predictions(STREAMER, 1).await.unwrap_err().status(), Some(503));
    assert_eq!(twitch.predictions(STREAMER, 1).await, Err(Error::SignInRequired));
    assert_eq!(update(&fake).await["requires_refresh"], true);
}

#[tokio::test]
async fn a_failed_reload_keeps_the_tokens_in_use() {
    let (twitch, fake) = start().await;
    twitch.predictions(STREAMER, 1).await.unwrap();
    fake.lock().unwrap().account = Value::Null;
    assert_eq!(twitch.reload(STREAMER).await, Err(Error::NoTokens));
    twitch.predictions(STREAMER, 1).await.unwrap();

    twitch.forget(STREAMER);
    assert_eq!(twitch.predictions(STREAMER, 1).await, Err(Error::NoTokens));
}

#[tokio::test]
async fn asks_nothing_without_the_scope() {
    let (twitch, fake) = start().await;
    fake.lock().unwrap().account["scope"] = "user:edit:broadcast".into();
    assert_eq!(twitch.create_clip(STREAMER, None).await, Err(Error::MissingScope("clips:edit")));
    assert!(calls(&fake).is_empty());
    twitch.create_marker(STREAMER, "old name of the same scope").await.unwrap();
}

#[tokio::test]
async fn tells_the_failures_apart_that_callers_handle() {
    let (twitch, fake) = start().await;
    queue(
        &fake,
        [
            refused(404, "the user is not streaming"),
            refused(404, "Channel offline."),
            refused(404, "not found"),
            refused(400, "prediction event already active, only one allowed"),
            refused(403, "channel points not enabled"),
        ],
    );
    assert_eq!(twitch.create_marker(STREAMER, "").await, Err(Error::StreamNotLive));
    assert_eq!(twitch.create_clip(STREAMER, None).await, Err(Error::StreamNotLive));
    assert_eq!(twitch.create_clip(STREAMER, None).await.unwrap_err().status(), Some(404));
    let create = async || twitch.create_prediction(STREAMER, "", ["", ""], 60).await;
    assert_eq!(create().await, Err(Error::PredictionActive));
    assert_eq!(create().await.unwrap_err().message(), "channel points not enabled");
}

#[tokio::test]
async fn repeats_after_server_errors_but_not_after_refusals() {
    let (twitch, fake) = start().await;
    queue(&fake, [refused(503, ""), refused(500, "")]);
    twitch.create_prediction(STREAMER, "", ["", ""], 60).await.unwrap_err();
    assert_eq!(calls(&fake).len(), 3);

    queue(&fake, [refused(400, "no")]);
    twitch.predictions(STREAMER, 1).await.unwrap_err();
    assert_eq!(calls(&fake).len(), 1);
}

#[tokio::test]
async fn waits_until_the_rate_limit_resets() {
    let (twitch, fake) = start().await;
    let reset = Timestamp::now().as_second() + 1;
    let limited = |remaining: &str| Reply {
        headers: vec![
            ("ratelimit-remaining", remaining.to_owned()),
            ("ratelimit-reset", reset.to_string()),
        ],
        ..refused(429, "slow down")
    };
    queue(&fake, [limited("0")]);
    twitch.predictions(STREAMER, 1).await.unwrap();
    assert!(Timestamp::now().as_second() >= reset);
    assert_eq!(calls(&fake).len(), 2);

    // The limit of a single endpoint. The bucket itself still has room.
    queue(&fake, [limited("700")]);
    assert_eq!(twitch.predictions(STREAMER, 1).await.unwrap_err().status(), Some(429));
}

#[tokio::test]
async fn repeats_a_lost_answer_only_where_that_is_safe() {
    let (twitch, fake) = start().await;
    let cut_off = || Reply { cut_off: true, ..reply(200, &json!({ "data": [] })) };
    queue(&fake, [cut_off()]);
    twitch.predictions(STREAMER, 1).await.unwrap();
    assert_eq!(calls(&fake).len(), 2);

    // Twitch may have created it already.
    queue(&fake, [cut_off()]);
    let error = twitch.create_prediction(STREAMER, "", ["", ""], 60).await.unwrap_err();
    assert!(matches!(error, Error::Network(_)));
    assert!(!error.to_string().contains("127.0.0.1"));
    assert_eq!(calls(&fake).len(), 1);
}

#[tokio::test]
async fn sends_a_chat_message_only_once() {
    let (twitch, fake) = start().await;
    let message = ChatMessage { broadcaster_id: "7", message: "hi", reply_parent_message_id: None };
    for status in [500, 429, 401] {
        queue(&fake, [refused(status, "no")]);
        let answer = twitch.send_message(message).await.unwrap();
        assert_eq!((answer.status, answer.message().as_str()), (status, "no"));
        assert_eq!(calls(&fake).len(), 1);
    }
}

#[tokio::test]
async fn checks_the_bot_once_a_minute_and_counts_no_answer_as_banned() {
    let (twitch, fake) = start().await;
    assert!(!twitch.bot_is_banned().await);
    twitch.set_bot_banned(true);
    assert!(twitch.bot_is_banned().await);
    assert_eq!(fake.lock().unwrap().lookups, 1);

    let (twitch, fake) = start().await;
    fake.lock().unwrap().account["requires_refresh"] = true.into();
    assert!(twitch.bot_is_banned().await);

    let (twitch, fake) = start().await;
    fake.lock().unwrap().account = Value::Null;
    assert!(twitch.bot_is_banned().await);
}

#[tokio::test]
async fn finds_or_creates_the_conduit_and_remembers_it() {
    let (twitch, fake) = start().await;
    queue(
        &fake,
        [
            refused(401, "Invalid OAuth token"),
            reply(200, &json!({ "data": [] })),
            reply(200, &json!({ "data": [{ "id": "created", "shard_count": 1 }] })),
            reply(200, &json!({ "data": [{ "id": "existing", "shard_count": 1 }] })),
            refused(500, "server error"),
        ],
    );
    let (one, two) = tokio::join!(twitch.conduit_id(false), twitch.conduit_id(false));
    assert_eq!((one.as_deref(), two.as_deref()), (Some("created"), Some("created")));
    assert_eq!(
        calls(&fake),
        [
            "GET eventsub/conduits app-1",
            "GET eventsub/conduits app-2",
            r#"POST eventsub/conduits app-2 {"shard_count":1}"#,
        ]
    );
    assert_eq!(twitch.conduit_id(true).await.as_deref(), Some("existing"));
    assert_eq!(twitch.conduit_id(true).await, None);
}

#[tokio::test]
async fn assigns_the_shard_with_a_fresh_token_and_retries() {
    let (twitch, fake) = start().await;
    queue(&fake, [refused(401, "no"), reply(202, &json!({ "data": [], "errors": [] }))]);
    assert!(twitch.assign_shard("session", "conduit", 0).await);
    let body = r#"{"conduit_id":"conduit","shards":[{"id":0,"transport":{"method":"websocket","session_id":"session"}}]}"#;
    assert_eq!(
        calls(&fake),
        [
            format!("PATCH eventsub/conduits/shards app-1 {body}"),
            format!("PATCH eventsub/conduits/shards app-2 {body}"),
        ]
    );

    queue(&fake, [reply(202, &json!({ "errors": [{ "message": "bad shard" }] }))]);
    assert!(!twitch.assign_shard("session", "conduit", 0).await);
    queue(&fake, [refused(500, "nope")]);
    calls(&fake);
    assert!(!twitch.assign_shard("session", "conduit", 5).await);
    assert_eq!(calls(&fake).len(), 1);
}

#[tokio::test]
async fn deletes_clips_through_the_website() {
    let (twitch, fake) = start().await;
    let ids = ["a".to_owned(), "b".to_owned()];
    twitch.delete_clips(STREAMER, &[]).await.unwrap();
    assert!(calls(&fake).is_empty());
    queue(&fake, [refused(500, "no")]);
    twitch.delete_clips(STREAMER, &ids).await.unwrap();
    let sent = calls(&fake);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with(r#"POST gql OAuth stored [{"extensions":{"persistedQuery":"#));
    assert!(sent[0].ends_with(
        r#""operationName":"Clips_DeleteClips","variables":{"input":{"slugs":["a","b"]}}}]"#
    ));

    let (twitch, fake) = start().await;
    fake.lock().unwrap().account = Value::Null;
    assert_eq!(twitch.delete_clips(STREAMER, &ids).await, Err(Error::NoTokens));
}

#[tokio::test]
async fn broadcasts_to_the_extension() {
    let (twitch, fake) = start().await;
    queue(&fake, [reply(204, &Value::Null), refused(429, "too many")]);
    twitch.broadcast(STREAMER, r#"{"items":[]}"#).await.unwrap();
    assert_eq!(twitch.broadcast(STREAMER, "").await.unwrap_err().status(), Some(429));
    let sent = &calls(&fake)[0];
    assert!(sent.starts_with("POST extensions/pubsub eyJhbGciOiJIUzI1NiJ9."));
    let body = r#"{"target":["broadcast"],"broadcaster_id":"40754777","message":"{\"items\":[]}"}"#;
    assert!(sent.ends_with(body));
}
