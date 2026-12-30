//! Setting up a streamer.

use serde_json::json;

use crate::fake::{start, CRITICAL, OTHERS};

#[tokio::test]
async fn gives_a_new_streamer_everything() {
    let service = start(&["1"]).await;
    service.world().stream = json!([{ "started_at": "2026-05-20T00:00:00Z" }]);
    service.events.set_up_user("1", true).await.unwrap();
    let world = service.world();
    let mut created: Vec<_> = world.creates.iter().map(|it| it.replace("1 ", "")).collect();
    // The critical ones come first.
    created[..4].sort();
    created[4..].sort();
    assert_eq!(created, [&CRITICAL[..], &OTHERS[..]].concat());
    assert_eq!(world.moderator_requests, 1);
    assert_eq!(
        world.written("users"),
        [&json!({
            "displayName": "Cool",
            "name": "cool",
            "stream_online": true,
            "stream_start_date": "2026-05-20T00:00:00.000Z"
        })]
    );
}

#[tokio::test]
async fn leaves_out_the_chat_while_the_bot_is_banned() {
    let service = start(&["1"]).await;
    service.events.twitch().bot_is_banned().await;
    service.events.twitch().set_bot_banned(true);
    service.events.set_up_user("1", true).await.unwrap();
    assert_eq!(service.world().creates.len(), 10);
    assert_eq!(service.world().moderator_requests, 0);
    assert!(!service.world().creates.contains(&"1 channel.chat.message".to_owned()));
}

#[tokio::test]
async fn tells_a_streamer_once_that_the_bot_is_banned_in_their_chat() {
    let service = start(&["1"]).await;
    service.world().moderator = (400, "user is banned");
    service.events.set_up_user("1", true).await.unwrap();
    assert_eq!(service.world().creates.len(), 10);
    {
        let world = service.world();
        let settings = world.written("settings");
        assert_eq!(settings.len(), 1);
        assert_eq!(
            (&settings[0]["disable_reason"], &settings[0]["userId"], &settings[0]["value"]),
            (&json!("BOT_BANNED"), &json!("user-1"), &json!(true))
        );
    }

    service.world().turn_off("1", "BOT_BANNED");
    service.events.set_up_user("1", true).await.unwrap();
    assert_eq!(service.world().creates.len(), 10);
    assert_eq!(service.world().written("settings").len(), 1);
}

#[tokio::test]
async fn subscribes_to_the_chat_if_the_bot_already_is_a_moderator_or_cannot_become_one() {
    for (status, message) in [(400, "user is already a mod"), (401, "no"), (422, "is a vip")] {
        let service = start(&["1"]).await;
        service.world().moderator = (status, message);
        service.events.set_up_user("1", true).await.unwrap();
        assert_eq!(service.world().creates.len(), 11);
        assert!(service.world().written("settings").is_empty());
    }
}

#[tokio::test]
async fn retries_critical_subscriptions_after_a_rate_limit() {
    let service = start(&["1"]).await;
    service.world().refusals.extend([(429, ""), (429, "")]);
    service.events.set_up_user("1", true).await.unwrap();
    assert_eq!(service.world().creates.len(), 13);

    let service = start(&["1"]).await;
    service.world().refused.insert("stream.online", (429, ""));
    service.world().refused.insert("channel.poll.end", (429, ""));
    assert!(service.events.set_up_user("1", true).await.is_err());
    let attempts = |event: &str| {
        service.world().creates.iter().filter(|create| create.ends_with(event)).count()
    };
    assert_eq!((attempts("stream.online"), attempts("channel.poll.end")), (3, 1));
}

#[tokio::test]
async fn only_critical_subscriptions_make_it_fail() {
    let service = start(&["1"]).await;
    service.world().refused.insert("channel.poll.end", (500, ""));
    service.events.set_up_user("1", true).await.unwrap();

    let service = start(&["1"]).await;
    service.world().refused.insert("stream.online", (500, ""));
    assert!(service.events.set_up_user("1", true).await.is_err());
}

#[tokio::test]
async fn one_new_token_serves_all_requests_that_twitch_rejects() {
    let service = start(&["1"]).await;
    service.world().refusals.push_back((401, "Invalid OAuth token"));
    service.events.set_up_user("1", true).await.unwrap();
    assert_eq!(service.world().app_tokens, 2);
    assert_eq!(service.world().creates.len(), 12);

    let service = start(&["1", "2"]).await;
    for event in CRITICAL {
        service.world().refused.insert(event, (401, "Invalid OAuth token"));
    }
    service.world().add_subscriptions("9", &CRITICAL);
    let report = service.events.check_subscriptions().await.unwrap();
    let error = "Authentication failed after token refresh: Invalid OAuth token".to_owned();
    assert_eq!(report.errors, [(error, 8)].into());
    assert_eq!(service.world().app_tokens, 2);
    // A rejected app token says nothing about the streamers.
    assert!(service.world().written("accounts").is_empty());
}

#[tokio::test]
async fn revokes_a_streamer_who_removed_access() {
    let service = start(&["1"]).await;
    service.world().refused.insert("user.update", (403, "missing proper authorization"));
    assert!(service.events.set_up_user("1", true).await.is_err());
    service.until(|world| !world.written("disable_notifications").is_empty()).await;
    let world = service.world();
    assert!(world.subscriptions.is_empty());
    // One created after the others were deleted would stay.
    assert_eq!(world.creates.last().unwrap(), "1 user.update");
    let accounts = world.written("accounts");
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0]["requires_refresh"], true);
    let settings = world.written("settings");
    assert_eq!(settings.len(), 1);
    assert_eq!(
        (&settings[0]["disable_reason"], &settings[0]["disable_metadata"]["requires_reauth"]),
        (&json!("TOKEN_REVOKED"), &json!(true))
    );
    // Nothing else is touched, such as the Steam accounts.
    assert!(world.writes.iter().all(|(to, _)| !to.starts_with("DELETE")));
}

#[tokio::test]
async fn keeps_the_reason_why_a_revoked_streamer_was_already_off() {
    let service = start(&["1"]).await;
    service.world().turn_off("1", "MANUAL_DISABLE");
    service.world().refused.insert("user.update", (403, "missing proper authorization"));
    service.events.set_up_user("1", true).await.unwrap_err();
    service.until(|world| !world.written("accounts").is_empty()).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(service.world().written("settings").is_empty());
}

#[tokio::test]
async fn does_nothing_for_a_banned_user() {
    let service = start(&["1"]).await;
    service.world().users[0]["banned_at"] = "2026-05-24T00:00:00".into();
    service.events.set_up_user("1", true).await.unwrap();
    assert!(service.world().creates.is_empty() && service.world().writes.is_empty());
    service.events.set_up_user("", true).await.unwrap();
    assert!(service.world().creates.is_empty());
}

#[tokio::test]
async fn looks_twice_for_a_new_account_and_subscribes_even_without_a_profile() {
    let service = start(&["1"]).await;
    service.world().hidden_accounts = 1;
    service.events.set_up_user("1", false).await.unwrap();
    assert_eq!(service.world().written("users").len(), 1);
    assert!(service.world().creates.is_empty());

    let service = start(&["1"]).await;
    service.world().hidden_accounts = 2;
    service.events.set_up_user("1", true).await.unwrap();
    assert!(service.world().written("users").is_empty());
    assert_eq!(service.world().creates.len(), 11);
}
