//! Reading what exists on Twitch and repairing what does not.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::fake::{start, Service, BOT, CRITICAL, OTHERS};

const IDS: [&str; 3] = ["1", "2", "3"];

/// Three streamers with one page of critical subscriptions each.
async fn start_complete() -> Service {
    let service = start(&IDS).await;
    for id in IDS {
        service.world().add_subscriptions(id, &CRITICAL);
    }
    service
}

fn unusual(id: &str, event: &str, status: &str, method: &str, condition: Value) -> Value {
    json!({
        "condition": condition, "id": id, "status": status,
        "transport": { "method": method }, "type": event
    })
}

#[tokio::test]
async fn creates_only_what_is_missing() {
    let service = start(&["1", "2"]).await;
    service.world().add_subscriptions("1", &CRITICAL);
    service.world().add_subscriptions("1", &OTHERS);
    service.world().add_subscriptions("2", &CRITICAL[1..]);
    service.world().add_subscriptions("2", &OTHERS[1..]);
    service.events.reconcile().await;
    assert_eq!(service.world().creates, ["2 channel.chat.message", "2 channel.poll.begin"]);

    let report = service.events.check_subscriptions().await.unwrap();
    assert_eq!((report.users, report.users_with_issues, report.fixed), (2, 0, 0));
    // The check did not read them again.
    assert_eq!(service.world().pages, [0, 1, 2, 3, 4]);
}

#[tokio::test]
async fn deletes_what_nothing_uses_and_replaces_what_lost_its_conduit() {
    let service = start_complete().await;
    let channel = json!({ "broadcaster_user_id": "1" });
    let app = json!({ "client_id": "client" });
    service.world().add_subscriptions("1", &OTHERS);
    for id in ["2", "3"] {
        service.world().add_subscriptions(id, &OTHERS);
    }
    service.world().subscriptions.remove(&("1".to_owned(), "stream.online".to_owned()));
    service.world().unusual = vec![
        unusual("webhook", "stream.online", "enabled", "webhook", channel.clone()),
        unusual("orphan", "stream.online", "enabled", "conduit", json!({})),
        unusual("dead", "stream.online", "conduit_deleted", "conduit", channel.clone()),
        unusual("future", "channel.future.event", "enabled", "conduit", json!({})),
        unusual("future status", "user.update", "future_status", "conduit", channel),
        unusual("grant", "user.authorization.grant", "enabled", "conduit", app.clone()),
        unusual("revoke", "user.authorization.revoke", "enabled", "conduit", app),
    ];
    service.events.reconcile().await;
    assert_eq!(service.world().creates, ["1 stream.online"]);
    assert_eq!(service.world().deletes, ["webhook", "orphan"]);
}

#[tokio::test]
async fn retries_only_the_page_that_failed() {
    // A server error, an unreadable page and a rejected token.
    for status in [503, 200, 401] {
        let service = start_complete().await;
        service.world().broken_page = Some((1, 1, status));
        service.events.check_subscriptions().await.unwrap();
        assert_eq!(service.world().pages, [0, 1, 1, 2]);
        assert!(service.world().creates.is_empty());
        assert_eq!(service.world().app_tokens, if status == 401 { 2 } else { 1 });
    }
}

#[tokio::test]
async fn repairs_nothing_after_a_failed_scan_and_tries_it_again() {
    let service = start_complete().await;
    let gap = ("3".to_owned(), "stream.online".to_owned());
    service.world().subscriptions.remove(&gap);
    service.world().broken_page = Some((1, 6, 503));
    let error = service.events.check_subscriptions().await.unwrap_err();
    assert_eq!(error, "Subscription page request failed with status 503");
    assert_eq!(service.world().pages, [0, 1, 1, 1, 1, 1, 1]);
    assert!(service.world().creates.is_empty());

    let report = service.events.check_subscriptions().await.unwrap();
    assert_eq!((report.users_with_issues, report.fixed), (1, 1));
    assert_eq!(service.world().creates, ["3 stream.online"]);
}

#[tokio::test]
async fn finishes_the_start_once_a_later_scan_completes() {
    let service = start_complete().await;
    service.world().broken_page = Some((0, 6, 503));
    service.events.reconcile().await;
    assert!(service.world().creates.is_empty());

    let events = Arc::clone(&service.events);
    let checks = tokio::spawn(async move { events.keep_checking().await });
    service.until(|world| world.creates.len() == IDS.len() * OTHERS.len()).await;
    checks.abort();
}

#[tokio::test]
async fn scans_again_when_the_first_scan_found_nothing() {
    let service = start(&IDS).await;
    let error = service.events.check_subscriptions().await.map(|report| report.fixed);
    assert_eq!(error, Ok(12));

    let service = start_complete().await;
    let subscriptions = std::mem::take(&mut service.world().subscriptions);
    service.world().refused.extend(CRITICAL.map(|event| (event, (500, "no"))));
    service.events.check_subscriptions().await.unwrap();
    service.world().subscriptions = subscriptions;
    service.world().creates.clear();
    let report = service.events.check_subscriptions().await.unwrap();
    assert_eq!(report.users_with_issues, 0);
    assert_eq!(service.world().pages, [0, 0, 1, 2]);
}

#[tokio::test]
async fn shares_a_scan_that_is_still_running() {
    let service = start_complete().await;
    let (one, two) =
        tokio::join!(service.events.check_subscriptions(), service.events.check_subscriptions());
    one.and(two).unwrap();
    assert_eq!(service.world().pages, [0, 1, 2]);
}

#[tokio::test]
async fn repairs_without_a_full_scan_after_three_failures_and_asks_only_once() {
    let service = start_complete().await;
    let gap = ("3".to_owned(), "stream.online".to_owned());
    service.world().subscriptions.remove(&gap);
    service.world().broken_page = Some((1, 100, 503));
    for _ in 0..2 {
        service.events.check_subscriptions().await.unwrap_err();
    }
    let report = service.events.check_subscriptions().await.unwrap();
    // Everything of the streamers on the pages that were not read.
    assert_eq!((report.fixed, service.world().creates.len()), (1, 8));
    service.events.check_subscriptions().await.unwrap();
    assert_eq!(service.world().creates.len(), 8);
}

#[tokio::test]
async fn reports_what_could_not_be_repaired() {
    let service = start(&["1"]).await;
    service.world().add_subscriptions("1", &CRITICAL[1..3]);
    service.world().refused.insert("user.update", (500, "twitch 500"));
    let report = service.events.check_subscriptions().await.unwrap();
    assert_eq!((report.users_with_issues, report.fixed), (1, 1));
    let error = "Subscription failed with status 500: twitch 500".to_owned();
    assert_eq!(report.errors, [(error, 1)].into());
}

#[tokio::test]
async fn needs_a_conduit_and_accounts() {
    let service = start_complete().await;
    service.world().conduits = json!([]);
    assert!(service.events.check_subscriptions().await.unwrap_err().contains("conduit"));

    let service = start(&[]).await;
    service.world().add_subscriptions("1", &CRITICAL);
    assert!(service.events.check_subscriptions().await.unwrap_err().contains("accounts"));
}

#[tokio::test]
async fn reads_every_account_and_only_those_that_can_be_used() {
    let service = start(&[]).await;
    {
        let mut world = service.world();
        world.accounts.clear();
        for id in 100_000..101_001 {
            world.add_account(&id.to_string());
        }
        for (id, column, value) in [
            ("200001", "provider", json!("other")),
            ("200002", "requires_refresh", json!(true)),
            ("200003", "scope", json!("openid")),
        ] {
            world.add_account(id);
            world.accounts.last_mut().unwrap()[column] = value;
        }
        world.add_account(BOT);
        world.accounts.last_mut().unwrap()["scope"] = "user:bot".into();
        // Fewer than asked for.
        world.max_rows = 400;
        world.add_subscriptions("1", &CRITICAL);
        world.refused.extend(CRITICAL.map(|event| (event, (409, ""))));
    }
    let report = service.events.check_subscriptions().await.unwrap();
    assert_eq!((report.users, report.fixed), (1001, 0));
}
