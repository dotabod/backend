use std::fs;
use std::time::Duration;

use dotabod_steam::proto::{emsg, gcmsg, BeginAuthRequest, ConnectionStatus, LoggedOff};
use dotabod_steam::proto::{MatchesMinimal, ProfileCard, SpectateFriendResponse};
use dotabod_steam::{Environment, Link, Stop};
use prost::Message;
use serde_json::json;
use tokio::time::{sleep, Instant};

use crate::fake::{look, World, DOTA};
use crate::node::{self, Frames};
use crate::{failed, start, start_in, Folder};

const HELLO: &str = "gc 4006";
const LOG_ON: &str = "5514";
const LOG_OFF: &str = "706";
const HEARTBEAT: &str = "703";
const GAMES: &str = "5410";
const BEGIN: &str = "Authentication.BeginAuthSessionViaCredentials#1";

const NO_CONNECTION: i32 = 3;
const INVALID_PASSWORD: i32 = 5;
const SERVICE_UNAVAILABLE: i32 = 20;

fn answers() -> World {
    let card = ProfileCard {
        account_id: Some(5),
        rank_tier: Some(80),
        lifetime_games: Some(3),
        ..ProfileCard::default()
    };
    let server = SpectateFriendResponse {
        server_steam_id: Some(90_071_996_842_377_217),
        ..SpectateFriendResponse::default()
    };
    let matches = MatchesMinimal { matches: vec![], last_match: Some(true) };
    let answers = [
        (gcmsg::GET_PROFILE_CARD, card.encode_to_vec()),
        (gcmsg::SPECTATE_FRIEND, server.encode_to_vec()),
        (gcmsg::MATCHES_MINIMAL, matches.encode_to_vec()),
    ];
    World { answers: answers.into(), ..World::default() }
}

fn frames(world: &World) -> Frames {
    let mut frames = Frames::new();
    for one in &world.received {
        let frame = format!("{} {}", node::to_hex(&one.header), node::to_hex(&one.body));
        let list = frames.entry(one.name.clone()).or_default();
        if list.last() != Some(&frame) {
            list.push(frame);
        }
    }
    frames
}

fn status(has_session: bool) -> ConnectionStatus {
    ConnectionStatus { status: Some(if has_session { 0 } else { 1 }) }
}

#[tokio::test(start_paused = true)]
async fn sends_the_same_bytes_as_node_with_a_saved_token() {
    let service = start(Environment::Production, answers()).await;
    service.reach(Link::Ready).await;
    let replies = json!([
        service.ask("getCard", &[json!(5)]).await,
        service.ask("getPlayerSummaries", &[json!([5, u32::MAX])]).await,
        service.ask("getUserSteamServer", &[json!(5)]).await,
        service.ask("getMatchMinimalDetails", &[json!({ "match_id": 8_123_456_789_u64 })]).await,
    ]);
    assert_eq!(replies, node::replies());

    service.until("the heartbeats", |world| world.count(HEARTBEAT) >= 3).await;
    look(&service.world).close();
    let has_both = |world: &World| world.count(HELLO) == 2 && world.count(HEARTBEAT) >= 5;
    service.until("the second session", has_both).await;

    let world = service.world.clone();
    let folder = service.log_off().await;
    assert_eq!(folder.read("refresh_token").unwrap(), node::token("renewed"));
    assert_eq!(folder.read("cell_id").unwrap(), "66");
    crate::fake::until(&world, "the logoff", |world| world.count(LOG_OFF) == 1).await;
    assert_eq!(frames(&look(&world)), node::frames("token"));
}

/// The encrypted password differs every time.
fn without_password(frame: &str) -> (String, usize, BeginAuthRequest) {
    let (header, body) = frame.split_once(' ').unwrap();
    let body = node::from_hex(body);
    let mut request = BeginAuthRequest::decode(&body[..]).unwrap();
    assert_eq!(request.encode_to_vec(), body, "a field is not known");
    request.encrypted_password = None;
    (header.to_owned(), body.len(), request)
}

#[tokio::test(start_paused = true)]
async fn sends_the_same_bytes_as_node_with_a_password() {
    let service = start_in(Folder::create(), Environment::Production, answers()).await;
    service.reach(Link::Ready).await;
    assert_eq!(service.folder.read("refresh_token").unwrap(), node::token("saved"));
    assert_eq!(
        service.folder.read("machineAuthToken.botname.txt").unwrap(),
        node::token("machine")
    );

    // The saved token is refused from now on, so the password has to be used again.
    let refusal = LoggedOff { result: Some(INVALID_PASSWORD) };
    look(&service.world).send(emsg::LOGGED_OFF, &refusal);
    service.until("the second session", |world| world.count(HELLO) == 2).await;
    let world = service.world.clone();
    service.log_off().await;
    crate::fake::until(&world, "the logoff", |world| world.count(LOG_OFF) == 1).await;

    let world = look(&world);
    assert_eq!(world.passwords, ["hunter2", "hunter2"]);
    let (mut sent, mut expected) = (frames(&world), node::frames("password"));
    sent.remove("gc 8009");
    let begun = [&mut sent, &mut expected].map(|frames| {
        let begun = frames.remove(BEGIN).unwrap();
        begun.iter().map(|frame| without_password(frame)).collect::<Vec<_>>()
    });
    assert_eq!(begun[0], begun[1]);
    assert_eq!(sent, expected);
}

#[tokio::test(start_paused = true)]
async fn tries_again_while_steam_is_busy() {
    // The third logon gets no answer at all.
    let logons = [SERVICE_UNAVAILABLE, 48, 0].into();
    let world = World { logons, broken_lists: 2, ..World::default() };
    let service = start(Environment::Production, world).await;
    service.reach(Link::Ready).await;
    let world = look(&service.world);
    // The last one includes the five seconds of silence.
    assert_eq!(world.gaps(LOG_ON), [1.0, 2.0, 9.0]);
    assert_eq!((world.connections, world.most_open), (4, 1));
    let lists = world.requests.iter().filter(|request| request.contains("GetCMList"));
    assert_eq!(lists.count(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_refused_logon_waits_longer_and_longer() {
    let world = World { logons: [15, 15, 15].into(), ..World::default() };
    let service = start(Environment::Production, world).await;
    assert_eq!(service.ask("getCard", &[json!(5)]).await, failed("Steam not connected"));
    service.reach(Link::Ready).await;
    let world = look(&service.world);
    let gaps = world.gaps(LOG_ON);
    let allowed = [2.0..=5.0, 5.0..=10.0, 10.0..=20.0];
    assert_eq!(gaps.len(), allowed.len());
    for (gap, allowed) in gaps.iter().zip(allowed) {
        assert!(allowed.contains(gap), "{gaps:?}");
    }
    assert_eq!(world.most_open, 1);
    // Only a wrong password makes the saved token useless.
    assert!(service.folder.read("refresh_token").is_some());
}

#[tokio::test(start_paused = true)]
async fn only_production_tries_again_after_a_refusal() {
    let world = World { logons: [15].into(), ..World::default() };
    let service = start(Environment::Other, world).await;
    service.until("the logon", |world| world.count(LOG_ON) == 1).await;
    sleep(Duration::from_secs(100)).await;
    assert_eq!(look(&service.world).connections, 1);
    service.log_off().await;
}

#[tokio::test(start_paused = true)]
async fn asks_the_coordinator_for_a_new_session_after_losing_it() {
    let service = start(Environment::Production, answers()).await;
    service.reach(Link::Ready).await;
    {
        let mut world = look(&service.world);
        world.coordinator_away = true;
        // Another game has a coordinator of its own.
        world.send_from_gc(730, gcmsg::CONNECTION_STATUS, &status(false));
    }
    sleep(Duration::from_millis(100)).await;
    assert_eq!(service.steam.link(), Link::Ready);

    look(&service.world).send_from_gc(DOTA, gcmsg::CONNECTION_STATUS, &status(false));
    service.reach(Link::Down).await;
    assert_eq!(service.ask("getCard", &[json!(5)]).await, failed("Steam not connected"));
    assert!(service.folder.read("gc-health.json").unwrap().contains(r#""gcReady":false"#));

    service.until("more hellos", |world| world.count(HELLO) == 4).await;
    look(&service.world).coordinator_away = false;
    service.reach(Link::Ready).await;
    assert_eq!(service.ask("getCard", &[json!(5)]).await[0], json!(null));
    assert!(service.folder.read("gc-health.json").unwrap().contains(r#""gcReady":true"#));
    let world = look(&service.world);
    assert_eq!(world.gaps(HELLO)[1..], [5.0, 6.0, 6.0]);
    // Started, stopped and started again, all in one session with Steam.
    let games: Vec<_> = world.named(GAMES).map(|one| one.body.is_empty()).collect();
    assert_eq!(games, [false, true, false]);
    assert_eq!(world.count(LOG_ON), 1);
}

#[tokio::test(start_paused = true)]
async fn gives_up_after_three_minutes_without_the_coordinator() {
    let started = Instant::now();
    let world = World { coordinator_away: true, ..World::default() };
    let service = start(Environment::Production, world).await;
    assert_eq!(service.session.await.unwrap(), Stop::GaveUp);
    let seconds = started.elapsed().as_secs();
    assert!((180..=195).contains(&seconds), "{seconds}");
    assert_eq!(look(&service.world).count(LOG_ON), 1);
}

#[tokio::test(start_paused = true)]
async fn logs_on_again_after_a_logoff_or_a_silent_connection() {
    let service = start(Environment::Production, answers()).await;
    service.reach(Link::Ready).await;
    assert_eq!(service.ask("getCard", &[json!(5)]).await[0], json!(null));

    let logged_off = LoggedOff { result: Some(NO_CONNECTION) };
    look(&service.world).send(emsg::LOGGED_OFF, &logged_off);
    service.reach(Link::Reconnecting).await;
    // This card was asked for a moment ago. Others cannot be loaded right now.
    assert_eq!(service.ask("getCard", &[json!(5)]).await[0], json!(null));
    assert_eq!(service.ask("getCard", &[json!(6)]).await, failed("Error getting medal"));
    service.reach(Link::Ready).await;
    assert_eq!(look(&service.world).most_open, 1);

    look(&service.world).freeze();
    service.reach(Link::Reconnecting).await;
    service.reach(Link::Ready).await;
    assert_eq!(look(&service.world).count(LOG_ON), 3);
}

#[tokio::test(start_paused = true)]
async fn an_unusable_token_leads_to_the_password() {
    let folder = Folder::create();
    fs::write(folder.0.join("refresh_token"), "not a token").unwrap();
    let service = start_in(folder, Environment::Production, World::default()).await;
    service.reach(Link::Ready).await;
    assert_eq!(look(&service.world).passwords, ["hunter2"]);
    assert_eq!(service.folder.read("refresh_token").unwrap(), node::token("saved"));
}
