//! The EventSub connection. Each outage that the comments mention happened in production.

use std::time::{Duration, Instant};

use serde_json::json;
use tokio::time::sleep;

use crate::fake::{start, start_alone, SPEED};

const fn scaled(seconds: u64) -> Duration {
    Duration::from_millis(seconds * 1000 / SPEED as u64)
}

#[tokio::test]
async fn points_the_conduit_at_the_session() {
    let mut service = start().await;
    assert!(!service.chat.is_eventsub_connected());
    let _twitch = service.session().await;
    assert!(service.chat.is_eventsub_connected());
    let shard = ("conduit-0".to_owned(), "session".to_owned());
    assert_eq!(service.world().shards, [shard]);
    assert_eq!(service.world().conduit_requests, [false]);
}

#[tokio::test]
async fn asks_for_a_fresh_conduit_if_twitch_refuses_the_shard() {
    let mut service = start().await;
    service.world().shard_errors = 2;
    let _twitch = service.session().await;
    service.until(|world| world.shards.len() == 3).await;
    let world = service.world();
    let conduits: Vec<_> = world.shards.iter().map(|(conduit, _)| conduit.as_str()).collect();
    assert_eq!(conduits, ["conduit-0", "conduit-1", "conduit-2"]);
    assert_eq!(world.conduit_requests, [false, true, true]);
}

#[tokio::test]
async fn moves_to_another_connection_without_losing_messages() {
    let mut service = start().await;
    let mut dota = service.client().await;
    let mut old = service.session().await;
    let session =
        json!({ "id": "session", "reconnect_url": format!("{}/moved", service.eventsub.url) });
    old.send("session_reconnect", json!({ "session": session })).await;
    let mut new = service.eventsub.next().await;
    assert_eq!((old.path.as_str(), new.path.as_str()), ("/ws", "/moved"));

    // Twitch uses the old one until it has welcomed the new one.
    old.chat("during").await;
    assert_eq!(dota.next_text().await, "during");
    assert!(old.is_open_for(Duration::from_millis(50)).await);
    new.welcome("next").await;
    old.closed().await;
    service.until(|world| world.shards.len() == 2).await;
    assert_eq!(service.world().shards[1], ("conduit-0".to_owned(), "next".to_owned()));
    new.chat("after").await;
    assert_eq!(dota.next_text().await, "after");
    assert!(service.chat.is_eventsub_connected());
    assert_eq!(service.eventsub.attempts(), 2);
}

#[tokio::test]
async fn returns_to_the_usual_address_if_the_move_fails() {
    let mut service = start().await;
    let mut old = service.session().await;
    let session =
        json!({ "id": "session", "reconnect_url": format!("{}/moved", service.eventsub.url) });
    old.send("session_reconnect", json!({ "session": session })).await;
    service.eventsub.next().await.close(4007).await;
    let mut new = service.eventsub.next().await;
    assert_eq!(new.path, "/ws");
    new.welcome("next").await;
    old.closed().await;
    assert!(service.chat.is_eventsub_connected());
}

#[tokio::test]
async fn reconnects_whatever_the_reason() {
    let mut service = start().await;
    let mut twitch = service.session().await;
    for code in [4000, 4003, 4004, 1000] {
        twitch.close(code).await;
        twitch = service.eventsub.next().await;
        twitch.welcome(&format!("after-{code}")).await;
        service.until(|world| world.shards.last().unwrap().1 == format!("after-{code}")).await;
    }
    // Without a goodbye.
    drop(twitch);
    service.eventsub.next().await.welcome("last").await;
    service.until(|world| world.shards.last().unwrap().1 == "last").await;
    // It never had to ask again.
    assert_eq!(service.world().conduit_requests, [false]);
}

/// Each new attempt to start once left the previous session behind, which kept reconnecting. After
/// ten days there were thousands, until Twitch refused the bot with status 429 (2026-06-19).
#[tokio::test]
async fn never_leaves_a_session_behind() {
    let mut service = start_alone().await;
    service.eventsub.refuse_with(503);
    service.start_events_service().await;
    // The watchdog starts over a few times.
    service.until(|world| world.conduit_requests.len() == 4).await;
    service.eventsub.refuse_with(0);
    let mut twitch = service.eventsub.next().await;
    twitch.welcome("session").await;
    let attempts = service.eventsub.attempts();
    assert!(twitch.is_open_for(scaled(20)).await);
    assert_eq!(service.eventsub.attempts(), attempts);
}

/// Connecting again at once would have kept that limit alive.
#[tokio::test]
async fn waits_after_too_many_connections() {
    let mut service = start_alone().await;
    service.eventsub.refuse_with(429);
    service.start_events_service().await;
    let begin = Instant::now();
    while service.eventsub.attempts() == 0 {
        sleep(Duration::from_millis(1)).await;
    }
    let first = Instant::now();
    assert!(first - begin < scaled(100));
    while service.eventsub.attempts() == 1 {
        sleep(Duration::from_millis(1)).await;
    }
    let waited = first.elapsed();
    assert!((scaled(14)..scaled(40)).contains(&waited), "{waited:?}");
    service.eventsub.refuse_with(0);
    service.eventsub.next().await.welcome("session").await;
    service.until(|world| world.shards.len() == 1).await;
}

/// The watchdog runs every 30 seconds, and the wait is up to 30 seconds long.
#[tokio::test]
async fn the_watchdog_does_not_cut_that_wait_short() {
    let mut service = start_alone().await;
    service.eventsub.refuse_with(429);
    service.start_events_service().await;
    sleep(scaled(75)).await;
    // Every wait is at least 15 seconds long, plus the moment the first one took to begin.
    assert!(service.eventsub.attempts() <= 6, "{}", service.eventsub.attempts());
    assert_eq!(service.world().conduit_requests, [false]);
}

/// The other half of that outage: a silent session has to be replaced by exactly one.
#[tokio::test]
async fn replaces_a_silent_session_with_exactly_one() {
    let mut service = start().await;
    let mut twitch = service.eventsub.next().await;
    for round in 0..3 {
        twitch.welcome_with_keepalive(&format!("session-{round}"), 5).await;
        service.until(|world| world.shards.len() == round + 1).await;
        let connected = Instant::now();
        let next = service.eventsub.next().await;
        // Six seconds of silence, and up to five more unless the watchdog notices it first.
        assert!(connected.elapsed() > scaled(5), "{:?}", connected.elapsed());
        twitch.closed().await;
        twitch = next;
    }
    twitch.welcome("last").await;
    service.until(|world| world.shards.len() == 4).await;
    assert!(twitch.is_open_for(scaled(40)).await);
    assert_eq!(service.eventsub.attempts(), 4);
}

#[tokio::test]
async fn anything_from_twitch_keeps_the_session_alive() {
    let mut service = start().await;
    let mut twitch = service.eventsub.next().await;
    twitch.welcome_with_keepalive("session", 10).await;
    for round in 0..10 {
        sleep(scaled(4)).await;
        if round % 2 == 0 {
            twitch.send("session_keepalive", json!({})).await;
        } else {
            twitch.chat("hello").await;
        }
    }
    assert!(service.chat.is_eventsub_connected());
    assert_eq!(service.eventsub.attempts(), 1);
}

/// Chat once stayed dead until a manual restart, because the Twitch events service was down at
/// the start and nothing tried again (2026-05-29).
#[tokio::test]
async fn starts_as_soon_as_the_events_service_is_up() {
    let mut service = start_alone().await;
    // Longer than the first request waits.
    sleep(scaled(17)).await;
    assert_eq!(service.eventsub.attempts(), 0);
    service.start_events_service().await;
    service.until(|world| !world.conduit_requests.is_empty()).await;
    let reachable = Instant::now();
    service.session().await;
    // The watchdog would have taken longer.
    assert!(reachable.elapsed() < scaled(8), "{:?}", reachable.elapsed());
}

/// `logs.rs` checks what this logs.
#[tokio::test]
async fn outlasts_a_long_outage_of_the_events_service() {
    let mut service = start_alone().await;
    // Twice as long as it takes to be reported.
    sleep(scaled(130)).await;
    service.start_events_service().await;
    service.session().await;
}

/// The answer can get lost while the connection to the Twitch events service comes back. Nothing
/// asked again after that, and chat stayed dead until a restart (2026-06-09).
#[tokio::test]
async fn the_watchdog_asks_again_after_a_lost_answer() {
    let mut service = start_alone().await;
    service.world().ignored_conduit_requests = 1;
    service.start_events_service().await;
    service.session().await;
    assert_eq!(service.world().conduit_requests, [false, false]);
}
