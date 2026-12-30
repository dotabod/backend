//! What is going on in each chat room. Port of `twitch/index.ts`, `pleb.ts` and `modsonly.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dotabod_common::twitch::{ChatSettings, Error, Twitch};
use serde_json::{json, Value};

use super::answers::Ask;
use super::table::Role;
use crate::streamer::Streamer;

pub const VERIFY_URL: &str = "dotabod.com/verify";
const MISSING_USER_EVERY: Duration = Duration::from_secs(10);
const RANK_WARNING_EVERY: Duration = Duration::from_secs(30);

/// A chat message as twitch-chat sends it.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// Without a leading `#`.
    pub channel: String,
    /// Empty if twitch-chat did not say.
    pub channel_id: String,
    pub user: String,
    pub user_id: String,
    pub role: Role,
    pub text: String,
    /// What to reply to. In a thread this is not the message itself.
    pub message_id: String,
    /// Groups the lines that answer this message.
    pub command_id: String,
}

impl Message {
    /// Reads the arguments of a `msg` event.
    pub fn read(args: &[Value]) -> Option<Self> {
        let [channel, user, text, details, ..] = args else { return None };
        let text_of = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let info = &details["userInfo"];
        let role = if info["isBroadcaster"] == true {
            Role::Broadcaster
        } else if info["isMod"] == true {
            Role::Moderator
        } else if info["isSubscriber"] == true {
            Role::Subscriber
        } else {
            Role::Viewer
        };
        let message_id = text_of(&details["messageId"]);
        let command_id = details["commandMessageId"].as_str().unwrap_or(&message_id).to_owned();
        Some(Self {
            channel: channel.as_str()?.trim_start_matches('#').to_owned(),
            channel_id: text_of(&details["channelId"]),
            user: user.as_str()?.to_owned(),
            user_id: text_of(&info["userId"]),
            role,
            text: text.as_str()?.to_owned(),
            message_id,
            command_id,
        })
    }

    pub fn is_staff(&self) -> bool {
        self.role >= Role::Moderator
    }
}

/// Whether the bot is off for this message. It can still be turned on again.
pub fn is_silenced(streamer: &Streamer, text: &str) -> bool {
    let word = text.split(' ').next().unwrap_or_default();
    streamer.is_on("commandDisable") && !["!toggle", "!disable", "!enable"].contains(&word)
}

/// The lowest rank tier that may chat, and its name if one is stored.
pub fn required_rank(streamer: &Streamer) -> Option<(f64, Option<String>)> {
    let setting = streamer.settings.get("rankOnly", streamer.subscription.as_ref());
    let name = setting["minimumRank"].as_str().filter(|name| !name.is_empty());
    let tier = setting["minimumRankTier"].as_f64()?;
    (setting["enabled"] == true).then(|| (tier, name.map(str::to_owned)))
}

#[derive(Default)]
struct State {
    /// When chat was last told that the streamer is unknown.
    missing: HashMap<String, Instant>,
    /// When chat was last told which rank it needs.
    rank_warned: HashMap<String, Instant>,
    /// Channels that let in the next viewer without a subscription.
    pleb: HashSet<String>,
    mods_only: HashSet<String>,
}

#[derive(Default)]
pub struct Rooms(Mutex<State>);

impl Rooms {
    /// Whether to tell chat that the bot does not know this streamer.
    pub fn reports_missing(&self, message: &Message, now: Instant) -> bool {
        message.text.starts_with('!')
            && is_due(&mut self.state().missing, &message.channel, MISSING_USER_EVERY, now)
    }

    pub fn is_known(&self, channel: &str) {
        self.state().missing.remove(channel);
    }

    /// Whether to tell chat which rank it needs, after a viewer was timed out.
    pub fn explains_rank(&self, channel: &str, now: Instant) -> bool {
        is_due(&mut self.state().rank_warned, channel, RANK_WARNING_EVERY, now)
    }

    /// Whether this is the one viewer that `!pleb` let in. Close the room again if so.
    pub fn was_let_in(&self, message: &Message) -> bool {
        message.role == Role::Viewer && self.state().pleb.remove(&message.channel_id)
    }

    /// `say` takes a text and whether it replies to the viewer.
    pub async fn let_pleb_in(
        &self,
        ask: &Ask<'_>,
        twitch: &Twitch,
        channel_id: &str,
        say: impl Fn(String, bool),
    ) -> Result<(), Error> {
        if twitch.bot_is_banned().await {
            return Ok(());
        }
        if !twitch.chat_settings(channel_id).await?.subscriber_only {
            say(ask.t("plebSubRequired", json!({})), false);
            return Ok(());
        }
        self.state().pleb.insert(channel_id.to_owned());
        twitch.update_chat_settings(channel_id, OPEN).await?;
        say(ask.t("pleb", json!({ "emote": "👇" })), false);
        Ok(())
    }

    /// Turns the mode on or off. `say` is as in `let_pleb_in`.
    pub async fn toggle_mods_only(
        &self,
        ask: &Ask<'_>,
        twitch: &Twitch,
        channel_id: &str,
        say: impl Fn(String, bool),
    ) -> Result<(), Error> {
        let was_on = self.state().mods_only.remove(channel_id);
        if was_on {
            say(ask.t("modsOnly", json!({ "context": "off" })), true);
        } else {
            self.state().mods_only.insert(channel_id.to_owned());
        }
        if !twitch.bot_is_banned().await {
            let settings = if was_on { OPEN } else { CLOSED };
            twitch.update_chat_settings(channel_id, settings).await?;
        }
        if !was_on {
            say(ask.t("modsOnly", json!({ "context": "on", "emote": "BASED Clap" })), true);
        }
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

const OPEN: ChatSettings = ChatSettings { emote_only: false, subscriber_only: false };
const CLOSED: ChatSettings = ChatSettings { emote_only: true, subscriber_only: true };
pub const SUBSCRIBERS_ONLY: ChatSettings =
    ChatSettings { emote_only: false, subscriber_only: true };

/// Whether the last time is long enough ago. If so, this is the new last time.
fn is_due(
    last: &mut HashMap<String, Instant>,
    channel: &str,
    every: Duration,
    now: Instant,
) -> bool {
    let due = last.get(channel).is_none_or(|at| now.duration_since(*at) > every);
    if due {
        last.insert(channel.to_owned(), now);
    }
    due
}

#[cfg(test)]
mod tests {
    use super::super::current::Current;
    use super::super::testing::{english, pro, twitch};
    use super::*;
    use crate::roster::Roster;

    fn message(text: &str, info: Value) -> Message {
        let details = json!({
            "channelId": "7", "commandMessageId": "m2", "messageId": "m1", "userInfo": info
        });
        Message::read(&[json!("streamer"), json!("viewer"), json!(text), details]).unwrap()
    }

    #[test]
    fn reads_messages() {
        let mods = message("hi", json!({ "isMod": true, "isSubscriber": true, "userId": "5" }));
        assert_eq!((mods.role, mods.user_id.as_str()), (Role::Moderator, "5"));
        assert_eq!((mods.message_id.as_str(), mods.command_id.as_str()), ("m1", "m2"));
        assert!(mods.is_staff());
        let owner = message("hi", json!({ "isBroadcaster": true, "isMod": true }));
        assert_eq!(owner.role, Role::Broadcaster);
        assert!(!message("hi", json!({ "isSubscriber": true })).is_staff());

        let old = json!({ "channelId": "7", "messageId": "m1" });
        let old = Message::read(&[json!("#a"), json!("b"), json!("c"), old]).unwrap();
        assert_eq!((old.channel.as_str(), old.command_id.as_str()), ("a", "m1"));
        assert_eq!(old.role, Role::Viewer);
        assert_eq!(Message::read(&[json!("a"), json!("b")]), None);
    }

    #[test]
    fn stays_silent_when_disabled_except_to_be_enabled() {
        let off = pro(&[("commandDisable", json!(true))]);
        assert!(is_silenced(&off, "!np"));
        assert!(is_silenced(&off, "!Toggle"));
        for text in ["!toggle", "!enable now", "!disable"] {
            assert!(!is_silenced(&off, text), "{text}");
        }
        assert!(!is_silenced(&pro(&[]), "!np"));
    }

    #[test]
    fn reads_the_required_rank() {
        let stored = json!(r#"{"enabled":true,"minimumRank":"Legend","minimumRankTier":50}"#);
        let streamer = pro(&[("rankOnly", stored)]);
        assert_eq!(required_rank(&streamer), Some((50.0, Some("Legend".to_owned()))));
        assert_eq!(required_rank(&pro(&[])), None);
        assert_eq!(required_rank(&Streamer { subscription: None, ..streamer }), None);
    }

    #[test]
    fn limits_warnings() {
        let (rooms, now) = (Rooms::default(), Instant::now());
        let command = message("!np", json!({}));
        assert!(!rooms.reports_missing(&message("hi", json!({})), now));
        assert!(rooms.reports_missing(&command, now));
        assert!(!rooms.reports_missing(&command, now + MISSING_USER_EVERY));
        rooms.is_known("streamer");
        assert!(rooms.reports_missing(&command, now + MISSING_USER_EVERY));

        assert!(rooms.explains_rank("a", now) && rooms.explains_rank("b", now));
        assert!(!rooms.explains_rank("a", now + RANK_WARNING_EVERY));
        let later = now + RANK_WARNING_EVERY + Duration::from_millis(1);
        assert!(rooms.explains_rank("a", later));
    }

    /// What was said, and whether as a reply.
    type Said = Vec<(String, bool)>;

    async fn run(rooms: &Rooms, twitch: &Twitch, pleb: bool) -> Said {
        let (i18n, roster, said) = (english(), Roster::default(), Mutex::new(Said::new()));
        let ask = Ask {
            i18n: &i18n,
            streamer: &pro(&[]),
            current: Current { packet: None, fresh: true, is_dev: false },
            roster: &roster,
            used: "",
            args: &[],
            multi_account: false,
        };
        let say = |text: String, reply: bool| said.lock().unwrap().push((text, reply));
        if pleb {
            rooms.let_pleb_in(&ask, twitch, "7", say).await.unwrap();
        } else {
            rooms.toggle_mods_only(&ask, twitch, "7", say).await.unwrap();
        }
        said.into_inner().unwrap()
    }

    const ALL_MODES_OFF: &str = r#"{"emote_mode":false,"subscriber_mode":false}"#;

    #[tokio::test]
    async fn lets_one_viewer_in() {
        let (rooms, viewer) = (Rooms::default(), message("hi", json!({})));
        let (open, sent) = twitch(false, false).await;
        let required = "!pleb command can only be used if sub only mode is enabled.";
        assert_eq!(run(&rooms, &open, true).await, [(required.to_owned(), false)]);
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert!(!rooms.was_let_in(&viewer));

        let (closed, sent) = twitch(false, true).await;
        assert_eq!(run(&rooms, &closed, true).await, [("One pleb IN 👇".to_owned(), false)]);
        assert!(sent.lock().unwrap()[1].ends_with(ALL_MODES_OFF));
        assert!(!rooms.was_let_in(&message("hi", json!({ "isSubscriber": true }))));
        assert!(rooms.was_let_in(&viewer));
        assert!(!rooms.was_let_in(&viewer));
    }

    #[tokio::test]
    async fn turns_mods_only_mode_on_and_off() {
        let (rooms, i18n) = (Rooms::default(), english());
        let text = |context: &str| {
            i18n.t("en", "modsOnly", &json!({ "context": context, "emote": "BASED Clap" }))
        };
        let (api, sent) = twitch(false, false).await;
        assert_eq!(run(&rooms, &api, false).await, [(text("on"), true)]);
        assert_eq!(run(&rooms, &api, false).await, [(text("off"), true)]);
        let sent = sent.lock().unwrap().clone();
        assert!(sent[0].ends_with(r#"{"emote_mode":true,"subscriber_mode":true}"#), "{sent:?}");
        assert!(sent[1].ends_with(ALL_MODES_OFF), "{sent:?}");
    }

    #[tokio::test]
    async fn changes_nothing_while_the_bot_is_banned() {
        let (rooms, (banned, sent)) = (Rooms::default(), twitch(true, true).await);
        assert!(run(&rooms, &banned, true).await.is_empty());
        assert_eq!(run(&rooms, &banned, false).await.len(), 1);
        assert!(sent.lock().unwrap().is_empty());
    }
}
