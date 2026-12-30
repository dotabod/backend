//! Commands with which moderators change how the bot works.

use dotabod_common::time;
use jiff::Timestamp;
use serde_json::{json, Value};

use super::answers::Ask;
use super::number::{parse_number, whole};
use super::rating::Rating;
use super::table::Action;

const VERIFY_URL: &str = "dotabod.com/verify";
const LONGEST_DELAY: f64 = 3000.0;
const RANKS: [&str; 8] =
    ["Herald", "Guardian", "Crusader", "Archon", "Legend", "Ancient", "Divine", "Immortal"];

/// What to do, in this order.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Say {
        text: String,
        reply: bool,
    },
    /// Stores a setting. It applies once the database reports the change.
    Save {
        key: &'static str,
        value: Value,
    },
    /// Stores when the record starts, applies it at once and sends the record to the overlay.
    ResetRecord {
        at: String,
    },
    /// Changes columns of the streamer's row in `users`.
    UpdateUser(Value),
    /// Changes columns of a row in `matches`.
    UpdateMatch {
        id: String,
        columns: Value,
    },
    Rate(Rating),
    /// Sends an event to the streamer's overlays.
    Overlay {
        event: &'static str,
        argument: Option<&'static str>,
    },
    Enable,
    Disable {
        details: Value,
    },
}

/// What these commands need to know besides the question.
#[derive(Clone, Copy)]
pub struct State<'a> {
    /// Who sent the command.
    pub user: &'a str,
    /// With a leading `#`.
    pub channel: &'a str,
    pub live: bool,
    pub beta_tester: bool,
    pub now: Timestamp,
}

/// `None` for other commands.
pub fn steps(action: Action, ask: &Ask<'_>, state: State<'_>) -> Option<Vec<Step>> {
    let reply = |key: &str, options: Value| Step::Say { text: ask.t(key, options), reply: true };
    let refresh = Step::Overlay { event: "refresh", argument: None };
    Some(match action {
        Action::Beta => {
            let context = if state.beta_tester { "off" } else { "on" };
            vec![
                Step::UpdateUser(json!({ "beta_tester": !state.beta_tester })),
                reply("betaTester", json!({ "channel": state.channel, "context": context })),
            ]
        }
        Action::Mute => {
            let chatting = ask.streamer.is_on("chatter");
            // Node announces the opposite of what it does.
            let key = if chatting { "unmuted" } else { "muted" };
            vec![Step::Save { key: "chatter", value: json!(!chatting) }, reply(key, json!({}))]
        }
        Action::Online => online(ask, state),
        Action::Only => only(ask),
        Action::Refresh => vec![reply("refresh", json!({})), refresh],
        Action::Resetwl => vec![
            Step::ResetRecord { at: time::iso(state.now) },
            reply("refresh", json!({})),
            refresh,
            reply("resetwl", json!({ "channel": state.channel })),
        ],
        Action::Setdelay => set_delay(ask),
        Action::Toggle if ask.streamer.is_on("commandDisable") => vec![Step::Enable],
        Action::Toggle => {
            let user = state.user;
            vec![Step::Disable {
                details: json!({
                    "additional_info": format!("Manually disabled by {user} via chat command"),
                    "command": "!toggle",
                    "disabled_by": user,
                }),
            }]
        }
        _ => return None,
    })
}

fn online(ask: &Ask<'_>, state: State<'_>) -> Vec<Step> {
    let online = ask.used == "online";
    let (name, opposite, context) =
        if online { ("online", "offline", "on") } else { ("offline", "online", "off") };
    let changes = state.live != online;
    let options = json!({
        "channel": state.channel,
        "command": opposite,
        "context": if changes { context } else { "none" },
        "state": ask.t(name, json!({})),
    });
    let mut steps = vec![Step::Say { text: ask.t("stream", options), reply: false }];
    if changes {
        let columns = json!({ "stream_online": online, "stream_start_date": null });
        steps.push(Step::UpdateUser(columns));
    }
    steps.push(Step::Overlay { event: "refresh-settings", argument: Some("mutate") });
    steps
}

fn only(ask: &Ask<'_>) -> Vec<Step> {
    let reply = |key: &str, options: Value| Step::Say { text: ask.t(key, options), reply: true };
    let mut current = ask.streamer.settings.get("rankOnly", ask.streamer.subscription.as_ref());
    let Some(typed) = ask.args.first() else {
        if current["enabled"] != true {
            return vec![reply("rankOnlyStatus", json!({ "context": "disabled", "rank": "" }))];
        }
        let rank = current["minimumRank"].as_str().filter(|rank| !rank.is_empty());
        let options =
            json!({ "context": "enabled", "rank": rank.unwrap_or(RANKS[0]), "url": VERIFY_URL });
        return vec![reply("rankOnlyStatus", options)];
    };
    // The dashboard expects this setting as JSON inside a string.
    let save = |value: &Value| Step::Save { key: "rankOnly", value: value.to_string().into() };
    let typed = typed.to_lowercase();
    if ["off", "disable", "stop"].contains(&typed.trim()) {
        current["enabled"] = json!(false);
        return vec![save(&current), reply("rankOnlyDisabled", json!({}))];
    }
    let found = RANKS.iter().zip(1..).find(|(rank, _)| typed.contains(&rank.to_lowercase()));
    let Some((rank, medal)) = found else {
        return vec![reply("rankOnlyInvalid", json!({ "validRanks": RANKS.join(", ") }))];
    };
    let value = json!({ "enabled": true, "minimumRank": rank, "minimumRankTier": medal * 10 });
    vec![save(&value), reply("rankOnlyEnabled", json!({ "rank": rank, "url": VERIFY_URL }))]
}

fn set_delay(ask: &Ask<'_>) -> Vec<Step> {
    let reply = |key: &str, options: Value| Step::Say { text: ask.t(key, options), reply: true };
    let Some(seconds) = ask.args.first().and_then(|typed| parse_number(typed)) else {
        return vec![reply("setStreamDelayNoArgs", json!({}))];
    };
    let seconds = seconds.clamp(0.0, LONGEST_DELAY);
    let answer = if seconds == 0.0 {
        reply("setStreamDelayRemoved", json!({}))
    } else {
        reply("setStreamDelay", json!({ "seconds": seconds }))
    };
    vec![Step::Save { key: "streamDelay", value: whole(seconds * 1000.0) }, answer]
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::Mutex;

    use super::super::current::Current;
    use super::super::notables::{edit, Notables};
    use super::super::parse::parse;
    use super::super::rating;
    use super::super::song::Moderator;
    use super::super::table::find;
    use super::super::testing::{database, english, pro};
    use super::*;
    use crate::roster::Roster;
    use crate::streamer::{SteamAccount, Streamer};

    /// Sorts the steps by kind, as the Vitest test does.
    fn effects(steps: Vec<Step>, notables: Vec<Value>) -> Value {
        let mut effects = json!({
            "notables": notables, "overlay": [], "rated": [], "records": 0, "said": [],
            "settings": [], "switched": [], "updates": []
        });
        let mut records = 0;
        for step in steps {
            let (kind, value) = match step {
                Step::Say { text, reply } => ("said", json!([text, reply])),
                Step::Save { key, value } => ("settings", json!([key, value])),
                Step::ResetRecord { at } => {
                    records += 1;
                    ("settings", json!(["wlResetAt", at]))
                }
                Step::UpdateUser(columns) => ("updates", json!(["token-abc", columns])),
                Step::UpdateMatch { id, columns } => ("updates", json!([id, columns])),
                Step::Rate(Rating { current, new, steam_id, tell_chat, force }) => {
                    let [current, new] = [current, new].map(whole);
                    ("rated", json!([current, new, steam_id, tell_chat, force]))
                }
                Step::Overlay { event, argument } => {
                    ("overlay", Value::from_iter([event].into_iter().chain(argument)))
                }
                Step::Enable => ("switched", json!(["enable"])),
                Step::Disable { details } => {
                    ("switched", json!(["disable", "MANUAL_DISABLE", details]))
                }
            };
            effects[kind].as_array_mut().expect("a list").push(value);
        }
        effects["records"] = records.into();
        effects
    }

    /// Knows only the player with the account 7.
    #[derive(Default)]
    struct Players(Mutex<Vec<Value>>);

    impl Notables for Players {
        type Error = Infallible;

        async fn save(&self, player: Value) -> Result<(), Infallible> {
            self.0.lock().unwrap().push(json!(["save", player]));
            Ok(())
        }

        async fn remove(&self, player: Value) -> Result<bool, Infallible> {
            let known = player["account_id"] == 7;
            self.0.lock().unwrap().push(json!(["remove", player]));
            Ok(known)
        }
    }

    impl Moderator for Players {
        async fn moderate(&self, text: &str) -> Option<String> {
            Some(text.to_owned())
        }
    }

    /// A Vitest test checks the same cases against Node.
    #[tokio::test]
    async fn matches_node() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../data/command_effects.json")).unwrap();
        let (i18n, roster) = (english(), Roster::default());
        for case in cases {
            let text = case["text"].as_str().unwrap();
            let settings = case["settings"].as_object().unwrap();
            let settings: Vec<_> =
                settings.iter().map(|(key, value)| (&**key, value.clone())).collect();
            let id = |value: &Value| value.as_u64().map(|id| u32::try_from(id).unwrap());
            let account = |account: &Value| SteamAccount {
                steam_id: id(&account[0]).unwrap(),
                mmr: account[1].as_f64().unwrap(),
                leaderboard_rank: None,
                has_name: true,
            };
            let parsed = parse(text).unwrap();
            let ask = Ask {
                i18n: &i18n,
                streamer: &Streamer {
                    accounts: case["accounts"].as_array().unwrap().iter().map(account).collect(),
                    mmr: 5000.0,
                    steam_id: id(&case["steamId"]),
                    ..pro(&settings)
                },
                current: Current { packet: None, fresh: true, is_dev: false },
                roster: &roster,
                used: &parsed.command,
                args: &parsed.args,
                multi_account: case["multiAccount"] == true,
            };
            let state = State {
                user: "modUser",
                channel: "#streamer",
                live: case["live"] == true,
                beta_tester: case["beta"] == true,
                now: Timestamp::UNIX_EPOCH,
            };
            let action = find(&parsed.command).unwrap().action;
            let players = Players::default();
            let steps = if action == Action::Np {
                let Ok(text) = edit(&ask, "channel-1", "modUser", &players, &players).await;
                vec![Step::Say { text: text.expect("an answer"), reply: true }]
            } else if let Some(steps) = steps(action, &ask, state) {
                steps
            } else {
                let (database, _) = database(case["rows"].clone()).await;
                rating::steps(action, &ask, state, &database).await.expect("a command")
            };
            let players = players.0.into_inner().unwrap();
            assert_eq!(effects(steps, players), case["effects"], "{text}");
        }
    }
}
