//! Every chat command and who may use it when.

use std::time::Duration;

use super::cooldowns;

/// Who sent a message. The bot's own admins may do everything.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Role {
    Viewer,
    Subscriber,
    Moderator,
    Broadcaster,
    Admin,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Aghs,
    Apm,
    Avg,
    Beta,
    Commands,
    Count,
    D2pt,
    Delay,
    Dotabod,
    Dotabuff,
    Fixdbl,
    Fixparty,
    Friends,
    Geo,
    Gm,
    Gpm,
    Hero,
    Innate,
    Items,
    Lg,
    Lgs,
    Locale,
    Lost,
    Match,
    Mmr,
    Modsonly,
    Mute,
    Np,
    Online,
    Only,
    Opendota,
    Ping,
    Pleb,
    Profile,
    Ranked,
    Recent,
    Refresh,
    Resetwl,
    Roshan,
    Set,
    Setdelay,
    Setmmr,
    Shard,
    Smurfs,
    Song,
    Spectators,
    Stats,
    Steam,
    Streamers,
    Test,
    Today,
    Toggle,
    Unresolved,
    Version,
    Winprobability,
    Wl,
    Won,
    Xpm,
}

#[derive(Debug)]
pub struct Command {
    pub name: &'static str,
    pub action: Action,
    pub aliases: &'static [&'static str],
    /// The streamer can switch the command off with this setting.
    pub setting: Option<&'static str>,
    /// Only works while the stream is live.
    pub only_live: bool,
    pub role: Role,
    pub cooldown: Duration,
}

impl Command {
    const fn new(name: &'static str, action: Action) -> Self {
        Self {
            name,
            action,
            aliases: &[],
            setting: None,
            only_live: false,
            role: Role::Viewer,
            cooldown: cooldowns::DEFAULT,
        }
    }

    const fn aliases(self, aliases: &'static [&'static str]) -> Self {
        Self { aliases, ..self }
    }

    const fn setting(self, setting: &'static str) -> Self {
        Self { setting: Some(setting), ..self }
    }

    const fn only_live(self) -> Self {
        Self { only_live: true, ..self }
    }

    const fn role(self, role: Role) -> Self {
        Self { role, ..self }
    }

    const fn cooldown(self, seconds: u64) -> Self {
        Self { cooldown: Duration::from_secs(seconds), ..self }
    }
}

pub fn find(typed: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.name == typed || command.aliases.contains(&typed))
}

/// Commands that need a match, with their settings. Chat is told once they work, and streamers
/// can have them run by themselves. Port of `delayed-commands.ts`.
pub const MATCH_COMMANDS: [(&str, &str); 8] = [
    ("!np", "commandNP"),
    ("!smurfs", "commandSmurfs"),
    ("!gm", "commandGM"),
    ("!lg", "commandLG"),
    ("!avg", "commandAvg"),
    ("!items", "commandItems"),
    ("!wp", "commandWinProbability"),
    ("!stats", "commandItems"),
];

pub static COMMANDS: &[Command] = &[
    Command::new("aghs", Action::Aghs).setting("commandAghs").only_live(),
    Command::new("apm", Action::Apm).setting("commandAPM").only_live(),
    Command::new("avg", Action::Avg).setting("commandAvg").only_live(),
    Command::new("beta", Action::Beta)
        .aliases(&["joinbeta", "leavebeta", "betaoff", "betaon"])
        .role(Role::Moderator)
        .cooldown(0),
    Command::new("commands", Action::Commands).setting("commandCommands"),
    Command::new("count", Action::Count),
    Command::new("d2pt", Action::D2pt)
        .aliases(&["dota2pt", "build", "builds", "getbuild"])
        .setting("commandBuilds")
        .only_live(),
    Command::new("delay", Action::Delay)
        .aliases(&["streamdelay"])
        .setting("commandDelay")
        .only_live(),
    Command::new("dotabod", Action::Dotabod),
    Command::new("dotabuff", Action::Dotabuff).setting("commandDotabuff"),
    Command::new("fixdbl", Action::Fixdbl).aliases(&["fixdd"]).role(Role::Moderator).cooldown(0),
    Command::new("fixparty", Action::Fixparty)
        .aliases(&["fixsolo"])
        .role(Role::Moderator)
        .cooldown(0),
    Command::new("friends", Action::Friends).role(Role::Admin),
    Command::new("geo", Action::Geo)
        .aliases(&["country", "location"])
        .setting("commandGeo")
        .role(Role::Moderator),
    Command::new("gm", Action::Gm).aliases(&["medals", "ranks"]).setting("commandGM").only_live(),
    Command::new("gpm", Action::Gpm).setting("commandGPM").only_live(),
    Command::new("hero", Action::Hero).setting("commandHero").only_live(),
    Command::new("innate", Action::Innate).setting("commandInnate").only_live(),
    Command::new("items", Action::Items).aliases(&["item"]).setting("commandItems").only_live(),
    Command::new("lg", Action::Lg).aliases(&["lastgame"]).setting("commandLG").only_live(),
    Command::new("lgs", Action::Lgs)
        .aliases(&["lastgamescore", "lgscore", "lgwl"])
        .setting("commandLGS"),
    Command::new("locale", Action::Locale).aliases(&["translation", "translatedby"]),
    Command::new("lost", Action::Lost).setting("commandLost").role(Role::Moderator).cooldown(0),
    Command::new("match", Action::Match).aliases(&["matchid"]).only_live(),
    Command::new("mmr", Action::Mmr).aliases(&["rank", "medal"]).setting("commandMmr"),
    Command::new("modsonly", Action::Modsonly)
        .aliases(&["modsonlyoff", "modsonlyon"])
        .setting("commandModsonly")
        .role(Role::Moderator)
        .cooldown(0),
    Command::new("mute", Action::Mute).aliases(&["unmute"]).role(Role::Moderator).cooldown(0),
    Command::new("np", Action::Np).setting("commandNP"),
    Command::new("online", Action::Online).aliases(&["offline"]).role(Role::Moderator).cooldown(0),
    Command::new("only", Action::Only).setting("commandOnly").role(Role::Moderator).cooldown(0),
    Command::new("opendota", Action::Opendota).setting("commandOpendota"),
    Command::new("ping", Action::Ping),
    Command::new("pleb", Action::Pleb).setting("commandPleb").role(Role::Moderator),
    Command::new("profile", Action::Profile).setting("commandProfile").only_live(),
    Command::new("ranked", Action::Ranked)
        .aliases(&["isranked"])
        .setting("commandRanked")
        .only_live(),
    Command::new("recent", Action::Recent)
        .aliases(&["history", "matches"])
        .setting("commandWon")
        .role(Role::Moderator)
        .cooldown(10),
    Command::new("refresh", Action::Refresh).role(Role::Moderator),
    Command::new("resetwl", Action::Resetwl).role(Role::Moderator).cooldown(0),
    Command::new("roshan", Action::Roshan)
        .aliases(&["rosh", "aegis"])
        .setting("commandRosh")
        .only_live(),
    Command::new("set", Action::Set)
        .aliases(&["cosmetics", "loadout"])
        .setting("commandSet")
        .only_live(),
    Command::new("setdelay", Action::Setdelay)
        .aliases(&["delay=", "setstreamdelay", "streamdelay="])
        .role(Role::Moderator)
        .cooldown(0),
    Command::new("setmmr", Action::Setmmr)
        .aliases(&["mmr=", "mmrset"])
        .role(Role::Moderator)
        .cooldown(0),
    Command::new("shard", Action::Shard).setting("commandShard").only_live(),
    Command::new("smurfs", Action::Smurfs)
        .aliases(&["lifetimes", "totals", "games", "smurf"])
        .setting("commandSmurfs")
        .only_live(),
    Command::new("song", Action::Song)
        .aliases(&["lastfm", "music", "nowplaying"])
        .setting("commandLastFm")
        .only_live(),
    Command::new("spectators", Action::Spectators)
        .aliases(&["specs"])
        .setting("commandSpectators")
        .only_live(),
    Command::new("stats", Action::Stats)
        .aliases(&["stat", "kda", "lh", "gold", "networth", "level"])
        .setting("commandItems")
        .only_live(),
    Command::new("steam", Action::Steam)
        .aliases(&["steamid", "account"])
        .setting("commandSteam")
        .role(Role::Moderator),
    Command::new("streamers", Action::Streamers).setting("commandStreamers"),
    Command::new("test", Action::Test).role(Role::Admin),
    Command::new("today", Action::Today).aliases(&["td"]).setting("commandToday"),
    Command::new("toggle", Action::Toggle)
        .aliases(&["disable", "enable"])
        .role(Role::Moderator)
        .cooldown(0),
    Command::new("unresolved", Action::Unresolved)
        .aliases(&["pending"])
        .setting("commandWon")
        .role(Role::Moderator)
        .cooldown(10),
    Command::new("version", Action::Version),
    Command::new("winprobability", Action::Winprobability)
        .aliases(&["win%", "wp"])
        .setting("commandWinProbability")
        .only_live(),
    Command::new("wl", Action::Wl).aliases(&["score", "winrate", "wr"]).setting("commandWL"),
    Command::new("won", Action::Won).setting("commandWon").role(Role::Moderator).cooldown(0),
    Command::new("xpm", Action::Xpm).setting("commandXPM").only_live(),
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// A Vitest test checks the same file against Node.
    #[test]
    fn matches_node() {
        let shared: Value = serde_json::from_str(include_str!("../../data/commands.json")).unwrap();
        let commands: Vec<_> = COMMANDS
            .iter()
            .map(|command| {
                json!({
                    "aliases": command.aliases,
                    "cooldown": command.cooldown.as_millis() as u64,
                    "name": command.name,
                    "onlyOnline": command.only_live,
                    "permission": command.role as u8,
                    "setting": command.setting,
                })
            })
            .collect();
        assert_eq!(Value::from(commands), shared["commands"]);
        assert_eq!(json!(MATCH_COMMANDS), shared["matchCommands"]);
    }

    #[test]
    fn finds_names_and_aliases() {
        assert_eq!(find("rosh").map(|command| command.name), Some("roshan"));
        assert_eq!(find("mmr=").map(|command| command.name), Some("setmmr"));
        assert!(find("clearsharing").is_none());
        assert!(find("").is_none());
    }
}
