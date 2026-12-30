//! Answers about everyone in the match, and about Roshan. Port of `lastgame.ts`, `smurfs.ts`,
//! `player-summaries.ts` and the commands that use them.

use std::future::Future;
use std::time::Duration;

use dotabod_common::database::Database;
use dotabod_common::socket_client::SocketClient;
use serde_json::{json, Value};

use super::answers::Ask;
use super::current::is_public;
use super::history::matches_url;
use super::number::thousands;
use super::table::Action;
use crate::app::App;
use crate::heroes::name_or_color;
use crate::objectives::{Aegis, Roshan};
use crate::packet::{get_str, is_playing_match, is_spectator};
use crate::roster::{Lookup, Roster, Source};

const TIMEOUT: Duration = Duration::from_secs(10);

pub trait Games: Lookup {
    /// The two latest stored games of a player, newest first.
    fn history(
        &self,
        account_id: u32,
    ) -> impl Future<Output = Result<Vec<Value>, Self::Error>> + Send;
}

impl Games for App {
    async fn history(&self, account_id: u32) -> Result<Vec<Value>, Self::Error> {
        let filter = json!({ "$or": [
            { "players.accountid": account_id }, { "teams.players.accountid": account_id }
        ] });
        self.mongo.latest("delayedGames", filter, 2).await
    }
}

/// What Steam knows about players. No answer counts as knowing nothing.
pub trait Profiles: Sync {
    /// Ranks and lifetime games, in the order of the accounts.
    fn cards(&self, accounts: &[u32]) -> impl Future<Output = Vec<Value>> + Send;

    fn summaries(&self, accounts: &[u32]) -> impl Future<Output = Vec<Value>> + Send;
}

impl Profiles for SocketClient {
    async fn cards(&self, accounts: &[u32]) -> Vec<Value> {
        let answer = self.request("getCards", [json!(accounts), json!(false)], TIMEOUT).await;
        list(answer.unwrap_or_default())
    }

    async fn summaries(&self, accounts: &[u32]) -> Vec<Value> {
        list(
            self.request("getPlayerSummaries", [json!(accounts)], TIMEOUT)
                .await
                .unwrap_or_default(),
        )
    }
}

fn list(value: Value) -> Vec<Value> {
    match value {
        Value::Array(list) => list,
        _ => Vec::new(),
    }
}

/// `None` for other commands.
pub async fn answer(
    action: Action,
    ask: &Ask<'_>,
    games: &impl Games,
    profiles: &impl Profiles,
    database: &Database,
) -> Option<String> {
    let answer = match action {
        Action::Geo => countries(ask, profiles).await,
        Action::Lg => last_game(ask, games, database).await,
        Action::Smurfs => lifetime_games(ask, games, profiles).await,
        _ => return None,
    };
    Some(answer.unwrap_or_else(|answer| answer))
}

async fn countries(ask: &Ask<'_>, profiles: &impl Profiles) -> Result<String, String> {
    ask.current.match_id().ok_or_else(|| ask.not_playing())?;
    let spectating = ask.current.packet.is_some_and(is_spectator);
    if !spectating && ask.roster.source != Source::SourceTv {
        return Err(ask.t("matchDataValveDisabled", json!({ "emote": "PoroSad" })));
    }
    if ask.roster.players.is_empty() {
        return Err(ask.t("matchData8500", json!({ "emote": "PoroSad" })));
    }
    let mut accounts: Vec<u32> = Vec::new();
    for account in ask.roster.players.iter().filter_map(|player| player.account_id) {
        if !accounts.contains(&account) {
            accounts.push(account);
        }
    }
    let summaries =
        if accounts.is_empty() { Vec::new() } else { profiles.summaries(&accounts).await };
    let flags: Vec<_> = ask
        .roster
        .players
        .iter()
        .map(|player| {
            let account = u64::from(player.account_id?);
            let found = summaries.iter().find(|summary| summary["account_id"] == account)?;
            found["country_code"].as_str().filter(|code| !code.is_empty()).map(flag)
        })
        .map(|flag| flag.unwrap_or_else(|| "?".to_owned()))
        .collect();
    Ok(ask.t("countryPlayerList", json!({ "countries": flags.join(" · ") })))
}

/// The flag emoji for a code such as `SE`, which is spelled with special letters.
pub fn flag(code: &str) -> String {
    let letter = |c: char| {
        let offset = u32::from(c.to_ascii_uppercase()) - u32::from('A');
        char::from_u32(u32::from('🇦') + offset)
    };
    if code.len() == 2 && code.chars().all(|c| c.is_ascii_alphabetic()) {
        code.chars().filter_map(letter).collect()
    } else {
        code.to_owned()
    }
}

/// The ID of the match, if there is anything to look up about its players.
pub fn known_match<'a>(ask: &Ask<'a>) -> Result<&'a str, String> {
    let match_id = ask.current.match_id().ok_or_else(|| ask.not_playing())?;
    if is_public(match_id) {
        Ok(match_id)
    } else {
        Err(ask.t("gameNotFound", json!({})))
    }
}

async fn lifetime_games(
    ask: &Ask<'_>,
    games: &impl Games,
    profiles: &impl Profiles,
) -> Result<String, String> {
    if ask.streamer.steam_id.is_none() {
        return Err(ask.no_steam_account());
    }
    let match_id = known_match(ask)?;
    let players = &ask.roster.players;
    if players.is_empty() {
        let game = games.game(match_id).await;
        game.map_err(|_| ask.t("gameNotFound", json!({})))?
            .ok_or_else(|| ask.missing_match_data())?;
    }
    // Ranks read from the stream come without the number of games.
    let ranked = players.iter().any(|player| player.rank.is_some_and(|rank| rank != 0.0));
    let accounts: Vec<_> = players.iter().map(|p| p.account_id.unwrap_or_default()).collect();
    let cards = if ranked { Vec::new() } else { profiles.cards(&accounts).await };
    let mut played: Vec<_> = players
        .iter()
        .zip(cards)
        .enumerate()
        .filter_map(|(index, (player, card))| {
            let games = card["lifetime_games"].as_u64().filter(|games| *games > 0)?;
            Some((games, name_or_color(player.hero_id.unwrap_or_default(), Some(index))?))
        })
        .collect();
    played.sort_by_key(|(games, _)| *games);
    let played: Vec<_> =
        played.iter().map(|(games, hero)| format!("{hero}: {}", thousands(*games))).collect();
    let list = if played.is_empty() { ask.t("unknown", json!({})) } else { played.join(" · ") };
    Ok(format!("{}: {list}", ask.t("lifetime", json!({}))))
}

async fn last_game(
    ask: &Ask<'_>,
    games: &impl Games,
    database: &Database,
) -> Result<String, String> {
    let account = ask.streamer.steam_id.ok_or_else(|| ask.no_steam_account())?;
    let history = games.history(account).await;
    let history = history.map_err(|_| ask.t("gameNotFound", json!({})))?;
    let id = |game: &Value| game["match"]["match_id"].as_str().unwrap_or_default().to_owned();
    let url = matches_url(&ask.streamer.name);
    let link = |url: &String| ask.t("lastgame.link", json!({ "url": url }));
    let current = match known_match(ask) {
        Ok(current) => current,
        Err(answer) => {
            // Valve lists no games of the best players, so our own record comes first.
            let known = has_finished_match(database, account).await
                || history.first().is_some_and(|game| !id(game).is_empty());
            let url = url.filter(|_| known);
            return Err(url.map_or(answer.clone(), |url| format!("{answer} · {}", link(&url))));
        }
    };
    let [first, second] = history.as_slice() else {
        if has_finished_match(database, account).await {
            return Ok(ask.t("matchData8500Alt", json!({ "command": "!lgs" })));
        }
        return Err(ask.t("noLastMatch", json!({ "emote": "PauseChamp" })));
    };
    let last = if id(first) == current { second } else { first };
    if ask.roster.players.is_empty() {
        return Err(ask.missing_match_data());
    }
    let none = || ask.t("lastgame.none", json!({}));
    if !is_public(&id(last)) || id(last) == current {
        return Err(none());
    }
    let before = Roster::of_game(last);
    let again: Vec<_> = ask
        .roster
        .players
        .iter()
        .enumerate()
        .filter(|(_, player)| player.account_id != Some(account))
        .filter_map(|(index, player)| {
            let same = before.players.iter().find(|old| old.account_id == player.account_id)?;
            Some((index, player.hero_id, same.hero_id))
        })
        .collect();
    let name = |hero: Option<u32>, index| name_or_color(hero.unwrap_or_default(), Some(index));
    let list: Vec<_> = again
        .iter()
        .enumerate()
        .map(|(position, (index, hero, last_hero))| {
            let options = json!({
                "currentMatchHero": name(*hero, *index),
                "lastMatchHero": name(*last_hero, position),
            });
            ask.t("lastgame.player", options)
        })
        .collect();
    let list = if list.is_empty() { none() } else { list.join(" · ") };
    let total = match again.len() {
        0 | 1 => String::new(),
        count => ask.t("lastgame.total", json!({ "count": count })),
    };
    let link = url.as_ref().map(|url| format!(" {}", link(url))).unwrap_or_default();
    Ok(format!("{total} {list}.{link}").trim().to_owned())
}

async fn has_finished_match(database: &Database, account: u32) -> bool {
    let query = [
        ("select", "matchId"),
        ("steam32Id", &format!("eq.{account}")),
        ("won", "not.is.null"),
        ("order", "created_at.desc"),
        ("limit", "1"),
    ];
    database.select("matches", &query).await.is_ok_and(|matches| !matches.is_empty())
}

/// `roshan` and `aegis` are the stored timers, and `now` is in Unix milliseconds.
pub fn objectives(
    ask: &Ask<'_>,
    roshan: Option<&Value>,
    aegis: Option<&Value>,
    now: i64,
) -> String {
    let packet = ask.current.packet;
    let playing = packet.filter(|packet| is_playing_match(packet, true, ask.current.is_dev));
    let Some(packet) = playing else { return ask.not_playing() };
    if get_str(packet, &["hero", "name"]).unwrap_or_default().is_empty() {
        return ask.t("noHero", json!({}));
    }
    let running = |roshan: &Roshan| roshan.min_seconds != 0.0 || roshan.max_seconds != 0.0;
    let Some(mut roshan) = roshan.and_then(Roshan::from_json).filter(running) else {
        return ask.t("roshanAlive", json!({ "emote": "Happi" }));
    };
    let locale = &ask.streamer.locale;
    roshan.refresh(now);
    let text = roshan.message(ask.i18n, locale);
    match aegis.and_then(Aegis::from_json) {
        Some(mut aegis) => {
            aegis.refresh(now);
            format!("{text} · {}", aegis.message(ask.i18n, locale))
        }
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::super::current::Current;
    use super::super::table::find as find_command;
    use super::super::testing::{all_languages, database, english, pro, replay, Case};
    use super::*;
    use crate::streamer::Streamer;

    struct Fake(Value);

    impl Profiles for Fake {
        async fn cards(&self, _accounts: &[u32]) -> Vec<Value> {
            list(self.0.clone())
        }

        async fn summaries(&self, _accounts: &[u32]) -> Vec<Value> {
            list(self.0.clone())
        }
    }

    /// A Vitest test checks the same cases against Node.
    #[tokio::test]
    async fn matches_node() {
        let i18n = all_languages();
        let mut checked = 0;
        for case in replay() {
            let Case { streamer, packet, roster, parsed, multi_account, game, realtime, rows } =
                case.load().await;
            let command = find_command(&parsed.command).expect("a command");
            let ((database, _), profiles) = (database(rows).await, Fake(realtime));
            for (locale, replies) in case.replies() {
                let ask = Ask {
                    i18n: &i18n,
                    streamer: &Streamer { locale: locale.clone(), ..streamer.clone() },
                    current: Current { packet: packet.as_ref(), fresh: true, is_dev: false },
                    roster: &roster,
                    used: &parsed.command,
                    args: &parsed.args,
                    multi_account,
                };
                let text = match command.action {
                    Action::Roshan => Some(objectives(&ask, None, None, 0)),
                    action => answer(action, &ask, &game, &profiles, &database).await,
                };
                if let Some(text) = text {
                    assert_eq!(json!([[text, true]]), *replies, "{} {locale}", case.text());
                    checked += 1;
                }
            }
        }
        assert!(checked > 100, "only {checked} answers were checked");
    }

    #[test]
    fn reads_the_roshan_timers() {
        let i18n = english();
        let packet = json!({
            "hero": { "name": "npc_dota_hero_lina" }, "map": {}, "player": { "activity": "playing" }
        });
        let ask = Ask {
            i18n: &i18n,
            streamer: &pro(&[]),
            current: Current { packet: packet.as_object(), fresh: false, is_dev: false },
            roster: &Roster::default(),
            used: "roshan",
            args: &[],
            multi_account: false,
        };
        let at =
            |millis: i64| json!(jiff::Timestamp::from_millisecond(millis).unwrap().to_string());
        let roshan = json!({
            "count": 1, "maxDate": at(660_000), "maxS": 660, "maxTime": "21:00",
            "minDate": at(480_000), "minS": 480, "minTime": "18:00"
        });
        let aegis = json!({
            "expireDate": at(300_000), "expireS": 300, "expireTime": "15:00", "heroName": "Lina",
            "playerId": 0, "snatched": false
        });
        let text = objectives(&ask, Some(&roshan), Some(&aegis), 0);
        assert!(
            text.contains("18:00") && text.contains("21:00") && text.contains("Lina"),
            "{text}"
        );
        assert!(!objectives(&ask, Some(&roshan), None, 0).contains("Lina"));
        let alive = "Roshan is currently alive Happi";
        assert_eq!(objectives(&ask, None, Some(&aegis), 0), alive);
        let over = json!({ "minS": 0, "maxS": 0 });
        assert_eq!(objectives(&ask, Some(&over), None, 0), alive);
        let idle = Ask { current: Current { packet: None, ..ask.current }, ..ask };
        assert_eq!(objectives(&idle, Some(&roshan), None, 0), "Not playing PauseChamp");
    }

    #[test]
    fn spells_flags() {
        assert_eq!((flag("SE"), flag("us")), ("🇸🇪".to_owned(), "🇺🇸".to_owned()));
        assert_eq!(flag("??"), "??");
    }
}
