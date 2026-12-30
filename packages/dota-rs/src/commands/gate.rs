//! Decides whether a chat message runs a command. Port of `command-handler.ts`.

use std::collections::HashSet;
use std::time::Instant;

use dotabod_common::i18n::I18n;
use serde_json::json;

use super::cooldowns::Cooldowns;
use super::parse::parse;
use super::suggest::Suggestions;
use super::table::{find, Command, Role};
use crate::settings::can_access;
use crate::streamer::Streamer;

/// The channel a message was sent in.
pub struct Channel<'a> {
    pub id: &'a str,
    pub streamer: &'a Streamer,
    pub live: bool,
}

#[derive(Debug)]
pub enum Decision {
    Ignore,
    /// Answer with this and do nothing else.
    Reply(String),
    Run(Run),
}

#[derive(Debug)]
pub struct Run {
    pub command: &'static Command,
    /// What the viewer typed, which may be an alias.
    pub used: String,
    pub args: Vec<String>,
    /// Goes after the first answer if there is room.
    pub suggestion: Option<String>,
}

pub struct Gate {
    /// Lowercase names. They skip cooldowns, permissions and switched off commands.
    admins: HashSet<String>,
    cooldowns: Cooldowns,
    suggestions: Suggestions,
}

impl Gate {
    pub fn new(admins: impl IntoIterator<Item = String>) -> Self {
        Self {
            admins: admins.into_iter().map(|name| name.to_lowercase()).collect(),
            cooldowns: Cooldowns::default(),
            suggestions: Suggestions::default(),
        }
    }

    pub fn is_admin(&self, name: &str) -> bool {
        self.admins.contains(&name.to_lowercase())
    }

    pub fn may(&self, name: &str, role: Role, required: Role) -> bool {
        role >= required || self.is_admin(name)
    }

    pub fn clean(&mut self, now: Instant) {
        self.cooldowns.clean(now);
    }

    pub fn decide(
        &mut self,
        i18n: &I18n,
        channel: &Channel<'_>,
        (name, role): (&str, Role),
        text: &str,
        now: Instant,
    ) -> Decision {
        let Some(parsed) = parse(text) else { return Decision::Ignore };
        let Some(command) = find(&parsed.command) else { return Decision::Ignore };
        let streamer = channel.streamer;
        if command.only_live && !channel.live {
            let options = json!({ "emote": "PauseChamp" });
            return Decision::Reply(i18n.t(&streamer.locale, "notLive", &options));
        }
        let admin = self.is_admin(name);
        let waiting =
            !admin && self.cooldowns.is_running(channel.id, command.name, command.cooldown, now);
        if let Some(setting) = command.setting.filter(|key| !admin && !streamer.is_on(key)) {
            let locked = !can_access(setting, streamer.subscription.as_ref());
            if waiting || !locked || streamer.settings.raw(setting) != json!(true) {
                return Decision::Ignore;
            }
            let options =
                json!({ "channel": streamer.name, "command": format!("!{}", command.name) });
            return Decision::Reply(i18n.t(&streamer.locale, "subscriptionRequired", &options));
        }
        if waiting || !self.may(name, role, command.role) {
            return Decision::Ignore;
        }
        self.cooldowns.restart(channel.id, command.name, command.cooldown, now);
        let suggestion = self.suggestions.next(i18n, streamer, channel.id, command.name, now);
        Decision::Run(Run { command, used: parsed.command, args: parsed.args, suggestion })
    }
}

#[cfg(test)]
mod tests {
    use super::super::cooldowns::DEFAULT;
    use super::super::testing::{english, pro};
    use super::*;
    use serde_json::Value;

    struct Chat {
        gate: Gate,
        streamer: Streamer,
        live: bool,
        now: Instant,
    }

    impl Chat {
        fn new(streamer: Streamer) -> Self {
            let gate = Gate::new(["TheAdmin".to_owned()]);
            Self { gate, streamer, live: true, now: Instant::now() }
        }

        /// The command that ran, the answer, or nothing.
        fn send(&mut self, name: &str, role: Role, text: &str) -> String {
            let channel = Channel { id: "1", streamer: &self.streamer, live: self.live };
            match self.gate.decide(&english(), &channel, (name, role), text, self.now) {
                Decision::Ignore => String::new(),
                Decision::Reply(text) => text,
                Decision::Run(run) => {
                    let args: String = run.args.iter().map(|arg| format!(" {arg}")).collect();
                    format!("{}/{}{args}", run.command.name, run.used)
                }
            }
        }
    }

    #[test]
    fn runs_commands_by_name_and_alias() {
        let mut chat = Chat::new(pro(&[]));
        assert_eq!(chat.send("a", Role::Moderator, "!History"), "recent/history");
        assert_eq!(chat.send("a", Role::Moderator, "!won 77 x"), "won/won 77 x");
        assert_eq!(chat.send("a", Role::Moderator, "!totally_not_a_command"), "");
        assert_eq!(chat.send("a", Role::Moderator, "just chatting"), "");
    }

    #[test]
    fn checks_permissions() {
        let mut chat = Chat::new(pro(&[]));
        assert_eq!(chat.send("a", Role::Subscriber, "!won"), "");
        assert_eq!(chat.send("a", Role::Broadcaster, "!won"), "won/won");
        assert_eq!(chat.send("a", Role::Broadcaster, "!test user"), "");
        assert_eq!(chat.send("theadmin", Role::Viewer, "!test user"), "test/test user");
    }

    #[test]
    fn a_viewer_without_permission_still_starts_the_cooldown() {
        let mut chat = Chat::new(pro(&[]));
        assert_eq!(chat.send("a", Role::Viewer, "!refresh"), "");
        assert_eq!(chat.send("b", Role::Moderator, "!refresh"), "");
        assert_eq!(chat.send("THEADMIN", Role::Viewer, "!refresh"), "refresh/refresh");
        chat.now += DEFAULT;
        assert_eq!(chat.send("b", Role::Moderator, "!refresh"), "refresh/refresh");
    }

    #[test]
    fn answers_offline_every_time() {
        let mut chat = Chat::new(pro(&[]));
        chat.live = false;
        let expected = "Stream not live PauseChamp . Actually live? Mods type !online";
        assert_eq!(chat.send("a", Role::Viewer, "!gm"), expected);
        assert_eq!(chat.send("a", Role::Viewer, "!gm"), expected);
        assert_eq!(chat.send("a", Role::Viewer, "!wl"), "wl/wl");
    }

    #[test]
    fn explains_a_command_that_needs_a_subscription_once_per_cooldown() {
        let mut chat = Chat::new(Streamer { subscription: None, ..pro(&[]) });
        let answer = chat.send("a", Role::Moderator, "!only off");
        assert!(answer.contains("dotabod.com/Streamer/gift"), "{answer}");
        assert!(!chat.send("a", Role::Viewer, "!np").is_empty());
        assert_eq!(chat.send("a", Role::Viewer, "!np"), "");
        assert_eq!(chat.send("theadmin", Role::Viewer, "!np"), "np/np");
    }

    #[test]
    fn says_nothing_when_the_streamer_switched_a_command_off() {
        let off = [("commandGM", Value::from(false))];
        assert_eq!(Chat::new(pro(&off)).send("a", Role::Moderator, "!gm"), "");
        let free = Streamer { subscription: None, ..pro(&off) };
        assert_eq!(Chat::new(free).send("a", Role::Moderator, "!gm"), "");
        assert_eq!(Chat::new(pro(&off)).send("theadmin", Role::Viewer, "!gm"), "gm/gm");
    }
}
