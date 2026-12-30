//! What dota receives.

use dotabod_common::socket_client::SocketClient;
use serde_json::{json, Value};

use crate::fake::{message, start, start_alone, Client};

#[tokio::test]
async fn relays_a_message_with_what_dota_needs() {
    let mut service = start().await;
    let mut dota = service.client().await;
    let mut twitch = service.session().await;
    let mut event = message("Привет \"du\" 😀");
    event["badges"] = json!([
        { "id": "1", "info": "", "set_id": "lead_moderator" },
        { "id": "12", "info": "14", "set_id": "subscriber" }
    ]);
    twitch.event("channel.chat.message", json!({}), event).await;
    let metadata = json!({
        "channelId": "1",
        "commandMessageId": "message",
        "messageId": "message",
        "userInfo": {
            "isBroadcaster": false, "isMod": true, "isSubscriber": true, "userId": "2"
        }
    });
    let args = vec![json!("streamer"), json!("viewer"), json!("Привет \"du\" 😀"), metadata];
    assert_eq!(dota.next().await, ("msg".to_owned(), args));

    // A reply starts with a mention and belongs to the thread of its parent.
    let mut event = message("@viewer !mmr");
    event["chatter_user_id"] = "1".into();
    event["reply"] = json!({ "parent_message_id": "parent", "parent_user_id": "2" });
    twitch.event("channel.chat.message", json!({}), event).await;
    let (_, args) = dota.next().await;
    assert_eq!(args[2], "!mmr");
    let info =
        json!({ "isBroadcaster": true, "isMod": false, "isSubscriber": false, "userId": "1" });
    let metadata = json!({
        "channelId": "1", "commandMessageId": "message", "messageId": "parent", "userInfo": info
    });
    assert_eq!(args[3], metadata);
}

#[tokio::test]
async fn ignores_messages_from_other_channels_and_unreadable_ones() {
    let mut service = start().await;
    let mut dota = service.client().await;
    let mut twitch = service.session().await;
    let mut shared = message("from another channel");
    shared["source_message_id"] = "other".into();
    twitch.event("channel.chat.message", json!({}), shared.clone()).await;
    shared.as_object_mut().unwrap().remove("source_message_id");
    twitch.event("channel.chat.message", json!({}), shared).await;
    twitch.event("channel.chat.message", json!({}), json!({ "message": null })).await;
    twitch.event("channel.follow", json!({}), json!({})).await;
    twitch.send("something_new", json!({})).await;
    twitch.chat("after").await;
    assert_eq!(dota.next_text().await, "after");
}

#[tokio::test]
async fn relays_polls_and_predictions() {
    let mut service = start().await;
    let mut dota = service.client().await;
    let mut twitch = service.session().await;
    let channel = json!({ "broadcaster_user_id": "1" });
    let poll = json!({ "title": "Poll", "choices": [{ "title": "A", "votes": 3 }] });
    twitch.event("channel.poll.progress", channel.clone(), poll).await;
    let data =
        json!({ "choices": [{ "title": "A", "totalVotes": 3 }], "endDate": "", "title": "Poll" });
    let name = json!("subscribeToChannelPollProgressEvents");
    assert_eq!(dota.next().await, ("event".to_owned(), vec![name, json!("1"), data]));

    let bet = json!({ "title": "Bet", "outcomes": [{ "title": "Yes", "users": 1 }] });
    twitch.event("channel.prediction.lock", channel, bet).await;
    let data = json!({ "endDate": "", "outcomes": [{ "title": "Yes" }], "title": "Bet" });
    let name = json!("subscribeToChannelPredictionLockEvents");
    assert_eq!(dota.next().await, ("event".to_owned(), vec![name, json!("1"), data]));
}

#[tokio::test]
async fn sends_to_every_client_that_is_still_connected() {
    let mut service = start().await;
    let mut first = service.client().await;
    let mut second = service.client().await;
    let mut twitch = service.session().await;
    twitch.chat("both").await;
    assert_eq!((first.next_text().await, second.next_text().await), ("both".into(), "both".into()));
    drop(second);
    twitch.chat("one").await;
    assert_eq!(first.next_text().await, "one");
    drop(first);

    // Dota is gone, which is noticed a moment later.
    while service.world().messages.is_empty() {
        twitch.chat("!ping").await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// In production, dota once connected right after the port had opened and before the handlers were
/// attached. It received nothing and could not answer for 22 hours.
#[tokio::test]
async fn serves_a_client_that_connects_the_moment_the_port_opens() {
    let mut service = start().await;
    let (socket, _incoming) = SocketClient::connect(&service.address);
    // Sent together with the connection.
    socket.emit("say", [json!("1"), json!("hello"), Value::Null]);
    service.until(|world| world.texts() == ["hello"]).await;

    let mut twitch = service.session().await;
    let mut dota = Client::connect(&service.address).await;
    twitch.chat("hi").await;
    assert_eq!(dota.next_text().await, "hi");
}

#[tokio::test]
async fn answers_only_a_ping_while_dota_is_away() {
    let mut service = start().await;
    let mut twitch = service.session().await;
    twitch.chat("!mmr").await;
    let mut event = message("@bot !ping");
    event["reply"] = json!({ "parent_message_id": "parent" });
    twitch.event("channel.chat.message", json!({}), event.clone()).await;
    // Twitch may deliver an event twice.
    twitch.event("channel.chat.message", json!({}), event).await;
    twitch
        .event("channel.chat.message", json!({}), {
            let mut event = message("!ping");
            event["message_id"] = "other".into();
            event
        })
        .await;
    service.until(|world| world.messages.len() == 2).await;
    let text = "Servers are rebooting...Try again soon PauseChamp";
    for parent in ["parent", "other"] {
        let expected = json!({
            "broadcaster_id": "1",
            "message": text,
            "reply_parent_message_id": parent,
            "sender_id": "999"
        });
        assert!(service.world().messages.contains(&expected), "{parent}");
    }
}

#[tokio::test]
async fn stays_silent_while_the_bot_is_banned() {
    let mut service = start_alone().await;
    service.world().bot_needs_refresh = true;
    service.start_events_service().await;
    let mut twitch = service.session().await;
    assert!(service.chat.twitch().bot_is_banned().await);
    let grant = |id| json!({ "client_id": "client", "user_id": id, "user_login": "someone" });
    twitch.chat("!ping").await;
    twitch.event("user.authorization.grant", json!({}), grant("1")).await;
    service.until(|world| world.told.len() == 1).await;
    let dota = service.client().await;
    dota.emit("say", [json!("1"), json!("hello"), Value::Null]);
    dota.sync().await;
    // Twitch announces when the bot is allowed again.
    twitch.event("user.authorization.grant", json!({}), grant("999")).await;
    service.until(|world| world.told.len() == 2).await;
    dota.emit("say", [json!("1"), json!("allowed"), Value::Null]);
    service.until(|world| !world.messages.is_empty()).await;
    assert_eq!(service.world().texts(), ["allowed"]);
}
