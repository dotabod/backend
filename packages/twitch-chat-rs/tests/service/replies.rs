//! What dota's answers turn into.

use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio::time::sleep;

use crate::fake::{dropped, sent, start, Answer, SPEED};

/// How long a delivered reply is remembered.
const REMEMBERED: Duration = Duration::from_millis(5000 / SPEED as u64);
/// More than enough for anything that is not supposed to happen.
const MOMENT: Duration = Duration::from_millis(100);

#[tokio::test]
async fn sends_only_what_twitch_needs() {
    let service = start().await;
    let dota = service.client().await;
    dota.emit("say", [json!("1"), json!("hello"), Value::Null]);
    dota.emit("say", [json!("2"), json!(""), json!("parent")]);
    dota.emit("whisper", [json!("3"), json!("psst")]);
    service.until(|world| world.messages.len() == 2 && world.whispers.len() == 1).await;
    let world = service.world();
    let announcement =
        world.messages.iter().find(|message| message["broadcaster_id"] == "1").unwrap();
    let expected = r#"{"broadcaster_id":"1","message":"hello","sender_id":"999"}"#;
    assert_eq!(announcement.to_string(), expected);
    let reply = json!({
        "broadcaster_id": "2",
        "message": "I'm sorry, I can't do that",
        "reply_parent_message_id": "parent",
        "sender_id": "999"
    });
    assert!(world.messages.contains(&reply));
    assert_eq!(world.whispers, [("3".to_owned(), json!({ "message": "psst" }))]);
}

#[tokio::test]
async fn keeps_the_order_within_a_command_only() {
    let service = start().await;
    let (finish, gate) = oneshot::channel();
    service.world().answers =
        [dropped("msg_duplicate"), Answer { gate: Some(gate), ..sent() }].into();
    let dota = service.client().await;
    dota.answer("Lina 1W", "today", 0);
    dota.answer("Total 1W", "today", 1);
    service.until(|world| world.messages.len() == 2).await;
    dota.answer("Pong", "ping", 0);
    service.until(|world| world.messages.len() == 3).await;
    sleep(MOMENT).await;
    assert_eq!(service.world().texts(), ["Lina 1W", "Lina 1W \u{34f}", "Pong"]);
    finish.send(()).unwrap();
    service.until(|world| world.messages.len() == 4).await;
    assert_eq!(service.world().texts()[3], "Total 1W");

    // The same summary can belong to another command.
    sleep(MOMENT / 5).await;
    dota.answer("Total 1W", "today", 1);
    dota.answer("Total 1W", "today-2", 1);
    service.until(|world| world.messages.len() == 5).await;
    sleep(MOMENT).await;
    assert_eq!(service.world().messages.len(), 5);
}

#[tokio::test]
async fn skips_a_repeated_line_only_at_the_same_position() {
    let service = start().await;
    let dota = service.client().await;
    for (text, part) in [("a", 0), ("b", 1), ("a", 2), ("a", 2)] {
        dota.answer(text, "batch", part);
    }
    service.until(|world| world.messages.len() == 3).await;
    sleep(MOMENT / 5).await;
    dota.answer("a", "batch", 2);
    sleep(MOMENT).await;
    assert_eq!(service.world().texts(), ["a", "b", "a"]);
    sleep(REMEMBERED).await;
    dota.answer("a", "batch", 2);
    service.until(|world| world.messages.len() == 4).await;
}

/// Both would otherwise count against the rate limit.
#[tokio::test]
async fn does_not_send_a_repeat_after_the_first_one_failed() {
    let service = start().await;
    let (refuse, gate) = oneshot::channel();
    let limited = Answer { status: 429, body: "private".to_owned(), gate: Some(gate) };
    service.world().answers = [limited].into();
    let dota = service.client().await;
    dota.answer("hello", "command", 0);
    dota.answer("hello", "command", 0);
    dota.sync().await;
    refuse.send(()).unwrap();
    service.until(|world| world.messages.len() == 1).await;
    sleep(MOMENT).await;
    assert_eq!(service.world().messages.len(), 1);
    // A failure is not remembered.
    dota.answer("hello", "command", 0);
    service.until(|world| world.messages.len() == 2).await;
}

#[tokio::test]
async fn sends_equal_announcements_but_not_equal_replies() {
    let service = start().await;
    let dota = service.client().await;
    for parent in [Value::Null, Value::Null, json!("parent"), json!("parent"), json!("other")] {
        dota.emit("say", [json!("1"), json!("hello"), parent]);
    }
    service.until(|world| world.messages.len() == 4).await;
    sleep(MOMENT).await;
    assert_eq!(service.world().messages.len(), 4);
}

#[tokio::test]
async fn retries_only_a_duplicate_and_only_once() {
    let service = start().await;
    let dota = service.client().await;
    let answer = |status, body: &str| Answer { status, body: body.to_owned(), gate: None };
    let answers = [
        ("duplicate", dropped("msg_duplicate"), 2),
        ("rejected", dropped("msg_rejected"), 1),
        ("limited", answer(429, "private"), 1),
        ("refused", answer(400, "private"), 1),
        ("broken", answer(200, "private"), 1),
        ("empty", answer(200, r#"{"data":[]}"#), 1),
        ("unnamed", answer(200, r#"{"data":[{"is_sent":true,"message_id":" "}]}"#), 1),
        ("odd", answer(200, r#"{"data":[{"is_sent":true,"message_id":42}]}"#), 1),
    ];
    for (command, answer, posts) in answers {
        service.world().messages.clear();
        service.world().answers = [answer].into();
        if command == "duplicate" {
            service.world().answers.push_back(dropped("msg_duplicate"));
        }
        dota.answer("hello", command, 0);
        service.until(|world| world.messages.len() == posts).await;
        sleep(MOMENT / 5).await;
        assert_eq!(service.world().messages.len(), posts, "{command}");
        // None of them counts as delivered.
        dota.answer("hello", command, 0);
        service.until(|world| world.messages.len() == posts + 1).await;
    }
    assert!(service.world().writes.is_empty());
}

#[tokio::test]
async fn a_stalled_request_does_not_hold_up_the_next_line() {
    let service = start().await;
    let (_never, gate) = oneshot::channel();
    service.world().answers = [Answer { gate: Some(gate), ..sent() }].into();
    let dota = service.client().await;
    dota.answer("first", "command", 0);
    dota.answer("second", "command", 1);
    service.until(|world| world.texts() == ["first", "second"]).await;
}

#[tokio::test]
async fn turns_the_bot_off_where_it_may_not_speak() {
    let service = start().await;
    let (refuse, first) = oneshot::channel();
    let (repeat, second) = oneshot::channel();
    let answers = [("followers_only_mode", first), ("msg_duplicate", second)];
    let answers = answers.map(|(code, gate)| Answer { gate: Some(gate), ..dropped(code) });
    service.world().answers = answers.into();
    let dota = service.client().await;
    dota.answer("first", "command", 0);
    service.until(|world| world.messages.len() == 1).await;
    dota.answer("waiting", "other", 0);
    service.until(|world| world.messages.len() == 2).await;
    refuse.send(()).unwrap();
    service.until(|world| !world.written("POST disable_notifications").is_empty()).await;
    // The second one was already on its way, but is not repeated.
    repeat.send(()).unwrap();
    dota.answer("late", "late", 0);
    sleep(MOMENT).await;
    assert_eq!(service.world().texts(), ["first", "waiting"]);
    {
        let world = service.world();
        let [setting] = world.written("POST settings")[..] else { panic!("one setting") };
        assert_eq!(
            (&setting["userId"], &setting["key"]),
            (&json!("user-1"), &json!("commandDisable"))
        );
        assert_eq!(
            (&setting["value"], &setting["disable_reason"]),
            (&json!(true), &json!("CHAT_PERMISSION_DENIED"))
        );
        let metadata = json!({
            "drop_reason": "followers_only_mode",
            "drop_reason_message": "followers only mode",
            "additional_info": "Bot is not a moderator and channel has followers-only mode enabled",
            "permission_required": "moderator"
        });
        assert_eq!(setting["disable_metadata"], metadata);
    }

    // The streamer turns it on again.
    dota.emit("clear-disable-cache", [json!({ "userId": "user-1" })]);
    dota.answer("welcome back", "enabled", 0);
    service.until(|world| world.messages.len() == 3).await;
}

/// In production, timeouts and dropped messages once left 104 streamers without the bot.
#[tokio::test]
async fn leaves_the_bot_on_after_a_refusal_that_passes() {
    let service = start().await;
    let codes = ["user_timed_out", "slow_mode", "automod_held", "channel_settings"];
    service.world().answers = codes.into_iter().map(dropped).collect();
    let dota = service.client().await;
    for part in 0..5 {
        dota.answer("hello", "command", part);
    }
    service.until(|world| world.messages.len() == 5).await;
    sleep(MOMENT).await;
    assert!(service.world().writes.is_empty());
}

#[tokio::test]
async fn tries_to_turn_the_bot_off_again_after_a_failure() {
    let service = start().await;
    service.world().answers = [dropped("user_warned"), dropped("user_warned")].into();
    service.world().failing_writes = 1;
    let dota = service.client().await;
    dota.answer("first", "command", 0);
    dota.answer("second", "command", 1);
    service.until(|world| !world.written("POST disable_notifications").is_empty()).await;
    let world = service.world();
    assert_eq!(world.messages.len(), 2);
    assert_eq!(world.written("POST settings")[0]["disable_metadata"]["warning_status"], "active");
}

#[tokio::test]
async fn an_offline_ping_never_turns_the_bot_off() {
    let mut service = start().await;
    let mut twitch = service.session().await;
    service.world().answers = [dropped("subs_only_mode")].into();
    twitch.chat("!ping").await;
    service.until(|world| world.messages.len() == 1).await;
    sleep(MOMENT).await;
    assert!(service.world().writes.is_empty());
}
