//! Passes chat messages on to dota. Port of `handleChatMessage`.
//!
//! This runs for every message in every channel, so texts are borrowed from what Twitch sent.

use std::borrow::Cow;
use std::sync::Arc;

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use crate::fit::is_space;
use crate::replies::Reply;
use crate::Chat;

const REBOOTING: &str = "Servers are rebooting...Try again soon PauseChamp";

#[derive(Deserialize)]
struct Notification<'a> {
    #[serde(borrow)]
    event: Event<'a>,
}

#[derive(Deserialize)]
struct Event<'a> {
    broadcaster_user_id: &'a str,
    broadcaster_user_login: &'a str,
    chatter_user_id: &'a str,
    chatter_user_login: &'a str,
    message_id: &'a str,
    #[serde(borrow)]
    message: Message<'a>,
    #[serde(borrow)]
    badges: Vec<Badge<'a>>,
    #[serde(borrow)]
    reply: Option<Parent<'a>>,
    /// Set if the message was written in another channel of a shared chat. Required, because
    /// without it nobody could tell.
    #[serde(deserialize_with = "Option::deserialize")]
    source_message_id: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    text: Cow<'a, str>,
}

#[derive(Deserialize)]
struct Badge<'a> {
    set_id: &'a str,
}

#[derive(Deserialize)]
struct Parent<'a> {
    parent_message_id: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Metadata<'a> {
    channel_id: &'a str,
    command_message_id: &'a str,
    message_id: &'a str,
    user_info: UserInfo<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UserInfo<'a> {
    is_broadcaster: bool,
    is_mod: bool,
    is_subscriber: bool,
    user_id: &'a str,
}

impl Chat {
    pub(crate) async fn relay(self: &Arc<Self>, payload: &str) -> serde_json::Result<()> {
        let Notification { event } = serde_json::from_str(payload)?;
        if event.source_message_id.is_some() {
            return Ok(());
        }
        let text = without_mention(&event.message.text);
        let parent = event.reply.and_then(|reply| reply.parent_message_id);
        let parent = parent.filter(|id| !id.is_empty()).unwrap_or(event.message_id);
        if self.has_clients() {
            let has = |badges: &[&str]| event.badges.iter().any(|it| badges.contains(&it.set_id));
            let metadata = Metadata {
                channel_id: event.broadcaster_user_id,
                command_message_id: event.message_id,
                message_id: parent,
                user_info: UserInfo {
                    is_broadcaster: event.broadcaster_user_id == event.chatter_user_id,
                    is_mod: has(&["moderator", "lead_moderator"]),
                    is_subscriber: has(&["subscriber"]),
                    user_id: event.chatter_user_id,
                },
            };
            let (channel, chatter) = (event.broadcaster_user_login, event.chatter_user_login);
            self.emit("msg", &(channel, chatter, text, metadata)).await;
        } else if text == "!ping" {
            let reply = Reply::new(
                event.broadcaster_user_id.to_owned(),
                REBOOTING.to_owned(),
                Some(parent.to_owned()),
                Some(event.message_id.to_owned()),
                0,
            );
            self.say(Reply { may_disable: false, ..reply });
        }
        Ok(())
    }
}

/// Twitch starts the text of a reply with the name of whom it answers, which hides a command.
fn without_mention(text: &str) -> &str {
    if text.starts_with('@') && text.contains('!') {
        let rest = text.find(' ').map_or("", |space| &text[space..]);
        rest.trim_matches(is_space)
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_commands_behind_a_mention() {
        for (text, expected) in [
            ("@streamer !mmr", "!mmr"),
            ("@streamer  !mmr \u{feff}", "!mmr"),
            ("@streamer hello", "@streamer hello"),
            ("@!mmr", ""),
            ("hi @streamer !mmr", "hi @streamer !mmr"),
        ] {
            assert_eq!(without_mention(text), expected, "{text}");
        }
    }

    /// `rust-chat-cases.test.ts` compares it with the translation that Node uses.
    #[test]
    fn answers_like_node() {
        #[derive(Deserialize)]
        struct Cases {
            rebooting: String,
        }
        let cases: Cases = serde_json::from_str(include_str!("../data/cases.json")).unwrap();
        assert_eq!(REBOOTING, cases.rebooting);
    }
}
