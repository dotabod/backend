//! Answers about past matches and tracked profiles. Port of `get-hero-win-loss.ts`,
//! `get-today-hero-stats.ts`, `get-dotabod-profile.ts` and the commands that use them.

use dotabod_common::database::{Database, Error};
use dotabod_common::{log, time};
use jiff::{SignedDuration, Timestamp};
use serde_json::{json, Value};

use super::answers::Ask;
use super::player::Found;
use super::table::Action;
use crate::chat_text::{fit, split};
use crate::heroes::{by_id, by_name, display_name, name_or_color, COLORS};
use crate::record::RANKED;
use crate::unresolved;

const HERO_DAYS: i64 = 30;
/// How far back a stream goes when its start is not known.
const SESSION: SignedDuration = SignedDuration::from_hours(12);

/// What has been played since when.
#[derive(Clone, Copy)]
pub struct Past<'a> {
    pub database: &'a Database,
    pub stream_start: Option<Timestamp>,
    pub now: Timestamp,
}

#[derive(Default)]
struct Record {
    wins: u32,
    losses: u32,
}

impl Record {
    fn add(&mut self, won: bool) {
        *(if won { &mut self.wins } else { &mut self.losses }) += 1;
    }
}

/// The lines to send, of which the first replies to the viewer. `None` for other commands.
pub async fn answer(action: Action, ask: &Ask<'_>, past: Past<'_>) -> Option<Vec<String>> {
    let line = match action {
        Action::Dotabuff | Action::Opendota => match profile(ask, past.database).await {
            Some(line) => line,
            None => return Some(Vec::new()),
        },
        Action::Hero => hero(ask, past).await.unwrap_or_else(|answer| answer),
        Action::Lgs => last_score(ask, past.database).await,
        Action::Profile => profile(ask, past.database).await.unwrap_or_else(|| {
            let hero = ask.find_in_match().map_or("", |found| found.hero_name());
            ask.t("dotabodProfileNotFound", json!({ "player": hero }))
        }),
        Action::Recent => recent(ask, past).await,
        Action::Today => return Some(today(ask, past).await),
        Action::Unresolved => unresolved(ask, past).await,
        _ => return None,
    };
    Some(vec![line])
}

/// `Err` holds the answer when there is nothing to count.
async fn hero(ask: &Ask<'_>, past: Past<'_>) -> Result<String, String> {
    let not_found = || ask.t("gameNotFound", json!({}));
    let owns = |account: Option<u32>| {
        let streamer = ask.streamer;
        account.is_some()
            && (account == streamer.steam_id
                || streamer.accounts.iter().any(|own| Some(own.steam_id) == account))
    };
    if ask.args.is_empty() {
        if !ask.current.has_hero() {
            return Err(ask.not_playing());
        }
        let found = ask.find_player()?;
        let listed = found.player.is_some_and(|player| player.get("accountid").is_some());
        let account = match found.account_id {
            None if found.is_streamer && !listed => ask.streamer.steam_id,
            account => account,
        };
        let own = found.is_streamer || owns(account);
        let record = hero_record(ask, past, found.hero_id, account, own).await;
        let picking = found.hero.and_then(|hero| hero["id"].as_f64()).is_some_and(|id| id != 0.0);
        let name = found.hero_name();
        return Ok(hero_line(ask, &record.ok_or_else(not_found)?, picking, name, name));
    }
    if !is_slot(ask.args) {
        let hero = by_name(&ask.args.concat(), &[]).ok_or_else(not_found)?;
        let record = hero_record(ask, past, Some(hero.id), ask.streamer.steam_id, true).await;
        return Ok(hero_line(ask, &record.ok_or_else(not_found)?, true, &hero.name, ""));
    }
    if !ask.current.has_hero() {
        return Err(ask.not_playing());
    }
    let found = Ask { args: &ask.args[..1], ..*ask }.find_player()?;
    let (Some(hero_id), Some(_)) = (found.hero_id, found.account_id) else {
        return Err(ask.missing_match_data());
    };
    let own = owns(found.account_id);
    let record = hero_record(ask, past, Some(hero_id), found.account_id, own).await;
    let name = name_or_color(hero_id, None).unwrap_or_default();
    let color = name_or_color(0, found.index).unwrap_or_default();
    Ok(hero_line(ask, &record.ok_or_else(not_found)?, own, name, color))
}

/// Whether a player is asked for by slot or color, and not a hero by name.
pub fn is_slot(args: &[String]) -> bool {
    args.first().is_some_and(|first| {
        COLORS.iter().any(|color| color.eq_ignore_ascii_case(first))
            || (1..=COLORS.len()).any(|slot| slot.to_string() == *first)
    })
}

fn hero_line(ask: &Ask<'_>, record: &Record, own: bool, hero: &str, color: &str) -> String {
    let period = ask.t("herostats.timeperiod.days", json!({ "count": HERO_DAYS }));
    let total = record.wins + record.losses;
    let mut options = json!({ "color": color, "heroName": hero, "timeperiod": period });
    if total == 0 {
        let key = if own { "herostats.noneStreamer" } else { "herostats.noneColor" };
        return ask.t(key, options);
    }
    options["count"] = total.into();
    options["winrate"] = (f64::from(record.wins) / f64::from(total) * 100.0 + 0.5).floor().into();
    ask.t(if own { "herostats.winrateStreamer" } else { "herostats.winrateColor" }, options)
}

/// `None` if the matches could not be read. Players without tracked matches have none.
async fn hero_record(
    ask: &Ask<'_>,
    past: Past<'_>,
    hero_id: Option<u32>,
    account: Option<u32>,
    own: bool,
) -> Option<Record> {
    let (Some(hero), Some(account)) = (hero_id.and_then(by_id), account) else {
        return Some(Record::default());
    };
    let user = if own {
        ask.streamer.token.clone()
    } else {
        let owner = steam_account(past.database, account, "userId").await.ok().flatten();
        match owner.as_ref().and_then(|owner| owner["userId"].as_str()) {
            Some(user) => user.to_owned(),
            None => return Some(Record::default()),
        }
    };
    let query = [
        ("select", "won"),
        ("userId", &format!("eq.{user}")),
        ("hero_name", &format!("eq.{}", hero.key)),
        ("won", "not.is.null"),
        ("created_at", &since(past.now - SignedDuration::from_hours(24 * HERO_DAYS))),
    ];
    match past.database.select("matches", &query).await {
        Ok(matches) => {
            let mut record = Record::default();
            matches.iter().for_each(|played| record.add(played["won"] == true));
            Some(record)
        }
        Err(error) => {
            let fields = json!({
                "error": error.to_string(), "heroId": hero.id, "isStreamer": own,
                "steam32Id": account,
            });
            log::error("[HERO] Failed to read tracked hero stats", fields);
            None
        }
    }
}

async fn today(ask: &Ask<'_>, past: Past<'_>) -> Vec<String> {
    if ask.streamer.steam_id.is_none() {
        return vec![ask.no_steam_account()];
    }
    let query = [
        ("select", "hero_name,won"),
        ("userId", &format!("eq.{}", ask.streamer.token)),
        ("won", "not.is.null"),
        ("hero_name", "not.is.null"),
        ("created_at", &since(past.session_start())),
        ("order", "created_at.asc"),
    ];
    let matches = past.database.select("matches", &query).await.unwrap_or_default();
    let mut heroes: Vec<(String, Record)> = Vec::new();
    let mut total = Record::default();
    for played in &matches {
        let Some(key) = played["hero_name"].as_str().filter(|key| !key.is_empty()) else {
            continue;
        };
        let name = display_name(key).map_or_else(|| key.to_owned(), |name| name.into_owned());
        let won = played["won"] == true;
        total.add(won);
        match heroes.iter_mut().find(|(hero, _)| *hero == name) {
            Some((_, record)) => record.add(won),
            None => {
                let mut record = Record::default();
                record.add(won);
                heroes.push((name, record));
            }
        }
    }
    let games = total.wins + total.losses;
    match heroes.as_slice() {
        [] => return vec![ask.t("today.noGames", json!({}))],
        [(hero, Record { wins, losses })] => {
            let line = |name: &str| {
                let options = json!({ "heroName": name, "losses": losses, "wins": wins });
                ask.t("today.single", options)
            };
            return vec![line(&fit(hero, line))];
        }
        _ => {}
    }
    let summary = json!({
        "count": games, "losses": total.losses, "total": games, "wins": total.wins,
    });
    let summary = format!(" · {}", ask.t("today.summary", summary));
    let last = heroes.len() - 1;
    let parts: Vec<_> = heroes
        .iter()
        .enumerate()
        .map(|(index, (hero, record))| {
            let score = match record {
                Record { wins, losses: 0 } => format!("{wins}W"),
                Record { wins: 0, losses } => format!("{losses}L"),
                Record { wins, losses } => format!("{wins}W {losses}L"),
            };
            // The totals stay with the last hero, so a long name cannot push them out.
            let end = if index == last { &*summary } else { "" };
            let part = |name: &str| format!("{name} {score}{end}");
            part(&fit(hero, part))
        })
        .collect();
    split(&parts, " | ", str::to_owned)
}

async fn recent(ask: &Ask<'_>, past: Past<'_>) -> String {
    let user = format!("eq.{}", ask.streamer.token);
    let start = since(past.session_start());
    let current = ask.current.match_id().map(|id| format!("neq.{id}"));
    let mut query = vec![
        ("select", "matchId,hero_name,won"),
        ("userId", &user),
        ("won", "not.is.null"),
        ("created_at", &start),
    ];
    query.extend(current.as_ref().map(|current| ("matchId", current.as_str())));
    query.extend([("order", "created_at.desc"), ("limit", "5")]);
    let matches = past.database.select("matches", &query).await.unwrap_or_else(|error| {
        let fields = json!({ "error": error.to_string(), "userId": ask.streamer.token });
        log::warn("[BETS] findResolvedMatchesInSession query failed", fields);
        Vec::new()
    });
    if matches.is_empty() {
        return ask.t("bets.noRecentMatches", json!({ "emote": "Okayeg" }));
    }
    let list: Vec<_> = matches
        .iter()
        .map(|played| {
            let key = played["hero_name"].as_str();
            let hero = key.and_then(display_name);
            let hero = hero.as_deref().or(key).unwrap_or("Unknown");
            let result = if played["won"] == true { "W" } else { "L" };
            format!("{} {result} ({hero})", played["matchId"].as_str().unwrap_or_default())
        })
        .collect();
    ask.t("bets.recentMatches", json!({ "emote": "PauseChamp", "matchList": list.join(", ") }))
}

async fn unresolved(ask: &Ask<'_>, past: Past<'_>) -> String {
    let current = ask.current.match_id().unwrap_or_default();
    let token = &ask.streamer.token;
    let matches = unresolved::load(past.database, token, current, past.session_start()).await;
    let matches = matches.unwrap_or_default();
    if matches.is_empty() {
        return ask.t("bets.noUnresolvedMatches", json!({ "emote": "Okayeg" }));
    }
    let list: Vec<_> = matches.iter().map(|open| open.describe(past.now)).collect();
    let options = json!({
        "count": matches.len(), "emote": "PauseChamp", "matchList": list.join(", "),
    });
    ask.t("bets.unresolvedMatches", options)
}

async fn last_score(ask: &Ask<'_>, database: &Database) -> String {
    let Some(account) = ask.streamer.steam_id else {
        return ask.no_steam_account();
    };
    let query = [
        ("select", "won,is_party,is_doubledown,kda,lobby_type,hero_name,created_at,updated_at"),
        ("steam32Id", &format!("eq.{account}")),
        ("won", "not.is.null"),
        ("order", "created_at.desc"),
        ("limit", "1"),
    ];
    let matches = database.select("matches", &query).await.unwrap_or_default();
    let Some(last) = matches.first() else {
        return ask.t("noLastMatch", json!({ "emote": "PauseChamp" }));
    };
    let t = |key: &str| ask.t(&format!("lastgamescore.{key}"), json!({}));
    let mut parts = vec![t(if last["won"] == true { "won" } else { "lost" })];
    if let Some(score) = score(&last["kda"]) {
        let hero = last["hero_name"].as_str().and_then(display_name);
        let hero = hero.map_or_else(|| ask.t("unknown", json!({})), |name| name.into_owned());
        parts.push(ask.t("lastgamescore.kda", json!({ "heroName": hero, "kdavalue": score })));
    }
    let at = |key: &str| last[key].as_str().and_then(time::parse);
    let minutes = at("updated_at").zip(at("created_at")).map_or(0, |(end, start)| {
        (end.as_millisecond() - start.as_millisecond()).div_euclid(60_000)
    });
    parts.push(ask.t("lastgamescore.duration", json!({ "minutes": minutes })));
    if last["is_party"] == true {
        parts.push(t("party"));
    }
    if last["is_doubledown"] == true {
        parts.push(t("double"));
    }
    if last["lobby_type"].as_i64() != Some(RANKED) {
        parts.push(t("unranked"));
    }
    parts.extend(matches_url(&ask.streamer.name));
    parts.join(" · ")
}

/// Kills, deaths and assists. `None` for rows that do not hold all three.
fn score(kda: &Value) -> Option<String> {
    let numbers: Option<Vec<_>> = ["kills", "deaths", "assists"]
        .into_iter()
        .map(|key| match kda.get(key)? {
            Value::Null => Some("0".to_owned()),
            number => number.as_f64().map(|number| number.to_string()),
        })
        .collect();
    Some(numbers?.join("/"))
}

/// A link to the profile of the streamer, or of the player asked about. `None` if that player's
/// account is not known.
async fn profile(ask: &Ask<'_>, database: &Database) -> Option<String> {
    let name = &ask.streamer.name;
    let link = |channel: &str, url: Option<String>| {
        ask.t("profileUrl", json!({ "channel": channel, "url": url.unwrap_or_default() }))
    };
    if ask.args.is_empty() {
        return Some(link(name, profile_url(name)));
    }
    let found = match ask.find_in_match() {
        Ok(found) => found,
        Err(answer) => return Some(answer),
    };
    let Found { account_id: Some(account), .. } = found else { return None };
    let own = ask.streamer.accounts.iter().any(|own| own.steam_id == account);
    let current = ask.streamer.steam_id == Some(account);
    let url = if own || current {
        profile_url(name)
    } else {
        let owner = steam_account(database, account, "users(name)").await.ok().flatten();
        let users = owner.map(|owner| owner["users"].clone()).unwrap_or_default();
        users.get(0).unwrap_or(&users)["name"].as_str().and_then(profile_url)
    };
    let hero = found.hero_name();
    Some(match url {
        Some(url) => link(if current { name } else { hero }, Some(url)),
        None => ask.t("dotabodProfileNotFound", json!({ "player": hero })),
    })
}

async fn steam_account(
    database: &Database,
    account: u32,
    columns: &str,
) -> Result<Option<Value>, Error> {
    let query = [("select", columns), ("steam32Id", &format!("eq.{account}"))];
    Ok(database.select("steam_accounts", &query).await?.into_iter().next())
}

fn profile_url(name: &str) -> Option<String> {
    let name = name.strip_prefix('#').unwrap_or(name).trim().to_lowercase();
    (!name.is_empty()).then(|| format!("dotabod.com/{name}"))
}

pub fn matches_url(name: &str) -> Option<String> {
    profile_url(name).map(|profile| format!("{profile}/matches"))
}

impl Past<'_> {
    fn session_start(&self) -> Timestamp {
        self.stream_start.unwrap_or(self.now - SESSION)
    }
}

fn since(at: Timestamp) -> String {
    format!("gte.{}", time::iso(at))
}

#[cfg(test)]
mod tests {
    use super::super::current::Current;
    use super::super::table::find as find_command;
    use super::super::testing::{all_languages, database, english, pro, replay, Case};
    use super::*;
    use crate::roster::Roster;
    use crate::streamer::Streamer;

    const START: Timestamp = Timestamp::UNIX_EPOCH;

    /// A Vitest test checks the same cases against Node.
    #[tokio::test]
    async fn matches_node() {
        let i18n = all_languages();
        let mut checked = 0;
        for case in replay() {
            let Case { streamer, packet, roster, parsed, multi_account, rows, .. } =
                case.load().await;
            let command = find_command(&parsed.command).expect("a command");
            let (database, _) = database(rows).await;
            let past = Past { database: &database, stream_start: Some(START), now: START };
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
                if let Some(lines) = answer(command.action, &ask, past).await {
                    let lines: Vec<_> =
                        lines.iter().enumerate().map(|(index, text)| (text, index == 0)).collect();
                    assert_eq!(json!(lines), *replies, "{} {locale}", case.text());
                    checked += 1;
                }
            }
        }
        assert!(checked > 100, "only {checked} answers were checked");
    }

    async fn ask(text: &str, rows: Value) -> (Vec<String>, Vec<String>) {
        let (i18n, roster) = (english(), Roster::default());
        let streamer = Streamer { steam_id: Some(5), token: "token".to_owned(), ..pro(&[]) };
        let ask = Ask {
            i18n: &i18n,
            streamer: &streamer,
            current: Current { packet: None, fresh: true, is_dev: false },
            roster: &roster,
            used: text,
            args: &[],
            multi_account: false,
        };
        let (database, sent) = database(rows).await;
        let past = Past { database: &database, stream_start: None, now: START };
        let action = find_command(text).expect("a command").action;
        let lines = answer(action, &ask, past).await.expect("an answer");
        let sent = sent.lock().expect("the log").clone();
        (lines, sent)
    }

    #[tokio::test]
    async fn describes_the_last_match() {
        let row = json!([{
            "created_at": "2026-05-22T11:00:00.500", "hero_name": "npc_dota_hero_lina",
            "is_doubledown": true, "is_party": true,
            "kda": { "assists": null, "deaths": 2, "kills": 10 },
            "lobby_type": 0, "updated_at": "2026-05-22T11:30:59+00:00", "won": true
        }]);
        let (lines, sent) = ask("lgs", row).await;
        let expected = "Won last game · 10/2/0 on Lina · 30m long · Party match · Double down · \
            Not ranked · dotabod.com/streamer/matches";
        assert_eq!(lines, [expected]);
        assert!(sent[0].contains("steam32Id=eq.5&won=not.is.null&order=created_at.desc&limit=1"));
        assert_eq!(ask("lgs", json!([])).await.0, ["Did not find a last match PauseChamp"]);
    }

    #[tokio::test]
    async fn looks_back_twelve_hours_without_a_stream_start() {
        let (_, sent) = ask("today", json!([])).await;
        assert!(sent[0].contains("created_at=gte.1969-12-31T12%3A00%3A00.000Z"), "{}", sent[0]);
    }
}
