//! Answers about the running match, from the stored game and from Steam. Port of
//! `realtime-stats.ts` and the commands that use it.

use std::future::Future;
use std::time::Duration;

use dotabod_common::log;
use dotabod_common::socket_client::{RequestError, SocketClient};
use serde_json::{json, Value};

use super::answers::Ask;
use super::current::is_public;
use super::table::Action;
use crate::game_data::Items;
use crate::packet::{is_arcade, is_spectator};
use crate::record::RANKED;
use crate::roster::{Lookup, Source};

const STATS_TIMEOUT: Duration = Duration::from_secs(10);

pub trait Steam: Sync {
    /// The players' stats in a match, two minutes late.
    fn live_stats(
        &self,
        request: Value,
    ) -> impl Future<Output = Result<Value, RequestError>> + Send;
}

impl Steam for SocketClient {
    async fn live_stats(&self, request: Value) -> Result<Value, RequestError> {
        self.request("getRealTimeStats", [request], STATS_TIMEOUT).await
    }
}

/// `None` for other commands. An error means the stored game could not be read, and then Node
/// says nothing.
pub async fn answer<L: Lookup>(
    action: Action,
    ask: &Ask<'_>,
    lookup: &L,
    steam: &impl Steam,
) -> Result<Option<String>, L::Error> {
    Ok(Some(match action {
        Action::Items => items(ask, lookup, steam).await.unwrap_or_else(|answer| answer),
        Action::Ranked => ranked(ask, lookup).await?,
        Action::Spectators => spectators(ask, lookup).await?,
        Action::Stats => stats(ask, lookup, steam).await.unwrap_or_else(|answer| answer),
        _ => return Ok(None),
    }))
}

async fn ranked<L: Lookup>(ask: &Ask<'_>, lookup: &L) -> Result<String, L::Error> {
    if ask.streamer.steam_id.is_none() {
        return Ok(ask.no_steam_account());
    }
    if ask.current.packet.is_some_and(is_arcade) || ask.current.match_id() == Some("0") {
        return Ok(ask.t("ranked_no", json!({})));
    }
    let Some(match_id) = played(ask) else { return Ok(ask.not_playing()) };
    let Some(game) = lookup.game(match_id).await? else { return Ok(ask.missing_match_data()) };
    let ranked = game["match"]["lobby_type"].as_i64() == Some(RANKED);
    Ok(ask.t("ranked", json!({ "context": if ranked { "yes" } else { "no" } })))
}

async fn spectators<L: Lookup>(ask: &Ask<'_>, lookup: &L) -> Result<String, L::Error> {
    let Some(match_id) = played(ask) else { return Ok(ask.not_playing()) };
    let Some(game) = lookup.game(match_id).await? else { return Ok(ask.missing_match_data()) };
    let count = game["spectators"].as_f64().unwrap_or_default();
    Ok(ask.t("spectators.count", json!({ "count": count })))
}

/// The public match the streamer plays, however old the packet is.
fn played<'a>(ask: &Ask<'a>) -> Option<&'a str> {
    let spectating = ask.current.packet.is_some_and(is_spectator);
    ask.current.match_id().filter(|id| is_public(id) && !spectating)
}

/// `Err` holds the answer when there are no items to list.
async fn items<L: Lookup>(ask: &Ask<'_>, lookup: &L, steam: &impl Steam) -> Result<String, String> {
    let found = ask.find_in_match()?;
    let data = Items::load();
    let names: Vec<_> = if ask.current.packet.is_some_and(is_spectator) {
        let carried = found.items.and_then(Value::as_object).into_iter().flatten();
        carried
            .filter_map(|(_, item)| Some(item["name"].as_str()?.replacen("item_", "", 1)))
            .map(|key| data.name_by_key(&key).to_owned())
            .filter(|name| !matches!(name.as_str(), "" | "empty"))
            .collect()
    } else {
        let game = live_stats(Action::Items, ask, lookup, steam).await?;
        let player = player(&game, found.account_id, found.index);
        let ids = player.and_then(|player| player["items"].as_array()).into_iter().flatten();
        ids.filter_map(|id| data.name_by_id(id.as_u64()?)).map(str::to_owned).collect()
    };
    let hero = found.hero_name();
    if names.is_empty() {
        return Err(ask.t("heroItems.empty", json!({ "heroName": hero })));
    }
    let mut counts: Vec<(&str, u32)> = Vec::new();
    for name in &names {
        match counts.iter_mut().find(|(listed, _)| listed == name) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    let list: Vec<_> = counts
        .into_iter()
        .map(|(name, count)| if count == 1 { name.to_owned() } else { format!("{name} x{count}") })
        .collect();
    Ok(ask.t("heroItems.list", json!({ "heroName": hero, "itemNames": list.join(" · ") })))
}

/// `Err` holds the answer when there are no stats.
async fn stats<L: Lookup>(ask: &Ask<'_>, lookup: &L, steam: &impl Steam) -> Result<String, String> {
    let found = ask.find_in_match()?;
    let line = |player: &Value, level: &Value, keys: [&str; 7]| {
        let [kills, deaths, assists, last_hits, denies, gold, net_worth] =
            keys.map(|key| player[key].clone());
        let count = |value: Value| value.as_f64().unwrap_or_default();
        let options = json!({
            "denies": denies,
            "gold": gold,
            "heroName": found.hero_name(),
            "kda": format!("{}/{}/{}", count(kills), count(deaths), count(assists)),
            "lasthits": last_hits,
            "level": level,
            "net_worth": net_worth,
        });
        ask.t("heroStats", options)
    };
    if ask.current.packet.is_some_and(is_spectator) {
        let player = found.player.filter(|player| player.get("last_hits").is_some());
        let level = found.hero.and_then(|hero| hero.get("level"));
        let (Some(player), Some(level)) = (player, level) else {
            return Err(ask.t("matchData8500", json!({ "emote": "PoroSad" })));
        };
        let keys = ["kills", "deaths", "assists", "last_hits", "denies", "gold", "net_worth"];
        return Ok(line(player, level, keys));
    }
    let game = live_stats(Action::Stats, ask, lookup, steam).await?;
    let player = player(&game, found.account_id, found.index);
    let player = player.ok_or_else(|| ask.missing_match_data())?;
    let keys = [
        "kill_count",
        "death_count",
        "assists_count",
        "lh_count",
        "denies_count",
        "gold",
        "net_worth",
    ];
    let line = line(player, &player["level"], keys);
    Ok(format!("{} {line}", ask.t("2mdelay", json!({}))))
}

async fn live_stats<L: Lookup>(
    action: Action,
    ask: &Ask<'_>,
    lookup: &L,
    steam: &impl Steam,
) -> Result<Value, String> {
    let match_id = ask.current.match_id().ok_or_else(|| ask.not_playing())?;
    if ask.roster.source != Source::SourceTv {
        // Valve only publishes the server of matches that can be watched.
        return Err(ask.t("matchDataValveDisabled", json!({ "emote": "PoroSad" })));
    }
    let not_found = || ask.t("gameNotFound", json!({}));
    let game = lookup.game(match_id).await.map_err(|_| not_found())?.unwrap_or_default();
    let server = game["match"]["server_steam_id"].as_str().filter(|id| !matches!(*id, "" | "0"));
    let request = json!({
        "forceRefetchAll": true,
        "match_id": match_id,
        "refetchCards": false,
        "steam_server_id": server.ok_or_else(|| ask.missing_match_data())?,
        "token": ask.streamer.token,
    });
    steam.live_stats(request).await.map_err(|error| match error {
        RequestError::TimedOut => ask.t("matchData8500", json!({ "emote": "PoroSad" })),
        RequestError::Refused(reason) => {
            if action == Action::Stats {
                let fields = json!({ "error": reason, "match_id": match_id });
                log::error("Error getting stats", fields);
            }
            not_found()
        }
    })
}

/// Finds a player by account, or else by their place: Radiant first, then Dire.
fn player(game: &Value, account_id: Option<u32>, index: Option<usize>) -> Option<&Value> {
    let teams = game["teams"].as_array()?;
    let by_account = account_id.and_then(|account_id| {
        let mut players =
            teams.iter().flat_map(|team| team["players"].as_array().into_iter().flatten());
        players.find(|player| player["accountid"].as_u64() == Some(account_id.into()))
    });
    by_account.or_else(|| {
        let index = index?;
        teams.get(index / 5)?["players"].get(index % 5)
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::super::current::Current;
    use super::super::table::find as find_command;
    use super::super::testing::{all_languages, english, pro, replay, Case, Game};
    use super::*;
    use crate::roster::Roster;
    use crate::streamer::Streamer;

    struct Fake {
        answer: Result<Value, String>,
        asked: Mutex<Vec<Value>>,
    }

    impl Fake {
        fn new(answer: Result<Value, String>) -> Self {
            Self { answer, asked: Mutex::default() }
        }
    }

    impl Steam for Fake {
        async fn live_stats(&self, request: Value) -> Result<Value, RequestError> {
            self.asked.lock().expect("the log").push(request);
            self.answer.clone().map_err(|reason| match reason.as_str() {
                "" => RequestError::TimedOut,
                _ => RequestError::Refused(reason),
            })
        }
    }

    /// A Vitest test checks the same cases against Node.
    #[tokio::test]
    async fn matches_node() {
        let i18n = all_languages();
        let mut checked = 0;
        for case in replay() {
            let Case { streamer, packet, roster, parsed, multi_account, game, realtime, .. } =
                case.load().await;
            let command = find_command(&parsed.command).expect("a command");
            let steam = Fake::new(Ok(realtime));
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
                let Ok(answer) = answer(command.action, &ask, &game, &steam).await;
                if let Some(text) = answer {
                    assert_eq!(json!([[text, true]]), *replies, "{} {locale}", case.text());
                    checked += 1;
                }
            }
        }
        assert!(checked > 100, "only {checked} answers were checked");
    }

    #[tokio::test]
    async fn explains_when_steam_does_not_answer() {
        let (i18n, streamer) = (english(), Streamer { token: "token".to_owned(), ..pro(&[]) });
        let packet = json!({ "hero": { "id": 1 }, "map": { "matchid": "77" } });
        let stored = json!({ "match": { "server_steam_id": "9029" } });
        let game = Game { game: Some(stored), history: Vec::new() };
        let ask = Ask {
            i18n: &i18n,
            streamer: &streamer,
            current: Current { packet: packet.as_object(), fresh: true, is_dev: false },
            roster: &Roster { source: Source::SourceTv, ..Roster::default() },
            used: "items",
            args: &[],
            multi_account: false,
        };
        for (error, key) in [("", "matchData8500"), ("Steam not connected", "gameNotFound")] {
            let steam = Fake::new(Err(error.to_owned()));
            let Ok(text) = answer(Action::Items, &ask, &game, &steam).await;
            assert_eq!(text, Some(ask.t(key, json!({ "emote": "PoroSad" }))));
            let expected = json!([{
                "forceRefetchAll": true, "match_id": "77", "refetchCards": false,
                "steam_server_id": "9029", "token": "token"
            }]);
            assert_eq!(json!(*steam.asked.lock().unwrap()), expected);
        }
    }
}
