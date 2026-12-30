//! Checks recorded match results against Valve. Port of `match-verification.ts`,
//! `match-store.ts`, `verify-recent-matches.ts` and `verification-backfill.ts`.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::time::Duration;

use dotabod_common::database::{Database, Error};
use dotabod_common::socket_client::{RequestError, SocketClient};
use dotabod_common::{log, time};
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::time::sleep;

use crate::heroes;

const COLUMNS: &str = "id,matchId,userId,myTeam,hero_name,steam32Id,won,is_party,lobby_type,\
    predictionId,created_at,updated_at";
const VALVE_TIMEOUT: Duration = Duration::from_secs(15);

const MINUTE_MS: i64 = 60 * 1000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
/// Older matches are left to the `verify-matches` program.
const CANDIDATE_FOR_MS: i64 = 48 * HOUR_MS;
/// Lets the bot finish its own changes to MMR and the prediction first.
const SETTLE_MS: i64 = 2 * MINUTE_MS;
/// A match that Valve does not have yet is usually still being played.
const RECHECK_MS: i64 = 10 * MINUTE_MS;
/// Valve has every scored match within minutes of its end.
const NOT_FOUND_AFTER_MS: i64 = 6 * HOUR_MS;
const CANDIDATES_PER_RUN: usize = 500;
const CHECKS_PER_RUN: usize = 100;
const SPACING: Duration = Duration::from_millis(500);

const PAGE_SIZE: usize = 500;
const MAX_FAILURES: u32 = 10;

/// A stored match that was not checked yet.
#[derive(Clone, Debug)]
pub struct Match {
    pub id: String,
    pub match_id: String,
    pub user_id: String,
    pub is_party: bool,
    pub lobby_type: Option<i64>,
    pub prediction_id: Option<String>,
    pub steam_id: Option<u32>,
    pub won: Option<bool>,
    created_at: String,
    hero_name: Option<String>,
    my_team: String,
    updated_at: String,
}

impl Match {
    fn read(row: &Value) -> Self {
        let text = |key: &str| row[key].as_str().map(str::to_owned);
        Self {
            id: text("id").unwrap_or_default(),
            match_id: text("matchId").unwrap_or_default(),
            user_id: text("userId").unwrap_or_default(),
            is_party: row["is_party"] == true,
            lobby_type: row["lobby_type"].as_i64(),
            prediction_id: text("predictionId").filter(|id| !id.is_empty()),
            steam_id: row["steam32Id"].as_u64().and_then(|id| id.try_into().ok()),
            won: row["won"].as_bool(),
            created_at: text("created_at").unwrap_or_default(),
            hero_name: text("hero_name"),
            my_team: text("myTeam").unwrap_or_default(),
            updated_at: text("updated_at").unwrap_or_default(),
        }
    }
}

struct Player {
    account_id: u64,
    hero_id: u64,
    team: u64,
}

/// Valve's short summary of one match.
struct ValveMatch {
    dire_score: i64,
    game_mode: i64,
    lobby_type: i64,
    outcome: i64,
    players: Vec<Player>,
    radiant_score: i64,
}

/// `None` if Valve does not have the match, or sent something else.
fn read_answer(answer: &Value, match_id: &str) -> Option<ValveMatch> {
    let found = answer["matches"].as_array()?.first()?;
    if read_match_id(&found["match_id"])? != match_id {
        return None;
    }
    let players = found["players"].as_array()?.iter().map(|player| {
        Some(Player {
            account_id: player["account_id"].as_u64()?,
            hero_id: player["hero_id"].as_u64()?,
            team: player["team_number"].as_u64()?,
        })
    });
    Some(ValveMatch {
        dire_score: found["dire_score"].as_i64()?,
        game_mode: found["game_mode"].as_i64()?,
        lobby_type: found["lobby_type"].as_i64()?,
        outcome: found["match_outcome"].as_i64()?,
        players: players.collect::<Option<_>>()?,
        radiant_score: found["radiant_score"].as_i64()?,
    })
}

/// The Steam service may send the two signed halves of the number.
pub(crate) fn read_match_id(id: &Value) -> Option<String> {
    let half = |key: &str| Some(id[key].as_i64()? as u32);
    match id {
        Value::String(id) => Some(id.clone()),
        Value::Number(id) => Some(id.to_string()),
        _ => Some(((u64::from(half("high")?) << 32) | u64::from(half("low")?)).to_string()),
    }
}

/// Asks the Steam service. `Ok(None)` means that Valve does not have the match.
async fn ask_valve(
    steam: &SocketClient,
    match_id: &str,
) -> Result<Option<ValveMatch>, RequestError> {
    let request = json!({ "match_id": match_id.parse::<u64>().unwrap_or_default() });
    let answer = steam.request("getMatchMinimalDetails", [request], VALVE_TIMEOUT).await;
    if let Err(error) = &answer {
        let fields = json!({ "error": error.to_string(), "matchId": match_id });
        log::info("[VERIFY] Valve match request failed", fields);
    }
    answer.map(|answer| read_answer(&answer, match_id))
}

#[derive(Debug, PartialEq)]
enum Decision {
    /// Only note why the stored result stays as it is.
    Mark(&'static str),
    Write(Correction),
}

#[derive(Debug, PartialEq)]
struct Correction {
    verification: &'static str,
    won: bool,
    dire_score: i64,
    game_mode: i64,
    lobby_type: i64,
    radiant_score: i64,
}

fn decide(row: &Match, valve: &ValveMatch) -> Decision {
    let winner = match valve.outcome {
        2 => "radiant",
        3 => "dire",
        // Not scored: someone left, the server crashed, or the match never started.
        _ => return Decision::Mark("not_scored"),
    };
    let Some(team) = find_team(row, valve) else {
        return Decision::Mark("team_unknown");
    };
    if team != row.my_team {
        return Decision::Mark("team_mismatch");
    }
    let won = winner == team;
    if row.won == Some(won) {
        return Decision::Mark("confirmed");
    }
    Decision::Write(Correction {
        verification: if row.won.is_none() { "resolved" } else { "corrected" },
        won,
        dire_score: valve.dire_score,
        game_mode: valve.game_mode,
        lobby_type: valve.lobby_type,
        radiant_score: valve.radiant_score,
    })
}

/// Finds the streamer by account, and by hero because private accounts are sent as 0. `None`
/// if the two disagree or neither is found.
fn find_team(row: &Match, valve: &ValveMatch) -> Option<&'static str> {
    let hero_id = row.hero_name.as_deref().and_then(heroes::id_by_key).map(u64::from);
    let on_hero: Vec<_> =
        valve.players.iter().filter(|player| Some(player.hero_id) == hero_id).collect();
    let account_id = row.steam_id.map(u64::from);
    let by_account = valve.players.iter().filter(|player| Some(player.account_id) == account_id);
    let mut teams =
        by_account.chain(on_hero.into_iter().filter(|_| only_one_on_hero(valve, hero_id)));
    let team = teams.next()?.team;
    if teams.any(|player| player.team != team) {
        return None;
    }
    match team {
        0 => Some("radiant"),
        1 => Some("dire"),
        _ => None,
    }
}

fn only_one_on_hero(valve: &ValveMatch, hero_id: Option<u64>) -> bool {
    valve.players.iter().filter(|player| Some(player.hero_id) == hero_id).count() == 1
}

/// Writes a decision and returns whether it was written. A result is only written while the row
/// still holds the value it was decided from, so a moderator's `!won` in the meantime counts.
async fn apply(database: &Database, row: &Match, decision: &Decision) -> bool {
    let correction = match decision {
        Decision::Mark(verification) => {
            mark(database, &row.id, verification).await;
            return true;
        }
        Decision::Write(correction) => correction,
    };
    let now = time::iso(Timestamp::now());
    let changes = json!({
        "dire_score": correction.dire_score,
        "game_mode": correction.game_mode,
        "lobby_type": correction.lobby_type,
        "radiant_score": correction.radiant_score,
        "updated_at": now,
        "verification": correction.verification,
        "verified_at": now,
        "won": correction.won
    });
    let id = format!("eq.{}", row.id);
    let unchanged = match row.won {
        None => "is.null",
        Some(true) => "eq.true",
        Some(false) => "eq.false",
    };
    let query = [("id", id.as_str()), ("won", unchanged), ("select", "id")];
    let written = database.update("matches", &query, &changes).await;
    if written.map_or(true, |rows| rows.is_empty()) {
        return false;
    }
    let is_correction = correction.verification == "corrected";
    let write = if is_correction { log::error } else { log::info };
    let fields = json!({
        "matchId": row.match_id,
        "previousWon": row.won,
        "userId": row.user_id,
        "verification": correction.verification,
        "won": correction.won
    });
    write("[VERIFY] Match result written from Valve data", fields);
    true
}

async fn mark(database: &Database, id: &str, verification: &str) {
    let changes =
        json!({ "verification": verification, "verified_at": time::iso(Timestamp::now()) });
    let query = [("id", format!("eq.{id}")), ("select", "id".to_owned())];
    let query = query.each_ref().map(|(key, value)| (*key, value.as_str()));
    // If this fails, the match is checked again on the next run.
    let _ = database.update("matches", &query, &changes).await;
}

struct Range<'a> {
    from: &'a str,
    before: &'a str,
    limit: usize,
    unresolved_only: bool,
}

async fn load(database: &Database, range: Range<'_>) -> Result<Vec<Match>, Error> {
    let from = format!("gte.{}", range.from);
    let before = format!("lt.{}", range.before);
    let limit = range.limit.to_string();
    let mut query = vec![
        ("select", COLUMNS),
        ("verified_at", "is.null"),
        ("created_at", from.as_str()),
        ("created_at", before.as_str()),
        ("order", "created_at.asc,id.asc"),
        ("limit", limit.as_str()),
    ];
    if range.unresolved_only {
        query.push(("won", "is.null"));
    }
    Ok(database.select("matches", &query).await?.iter().map(Match::read).collect())
}

/// The streamers loaded in memory. The others get their result without the rest.
pub trait Streamers {
    fn is_playing(&self, user_id: &str, match_id: &str) -> bool;

    /// Updates MMR, the prediction and the overlay, like a moderator's `!won` would.
    /// `is_correction` means that the opposite result was stored before.
    fn result_written(
        &self,
        row: &Match,
        won: bool,
        is_correction: bool,
    ) -> impl Future<Output = ()> + Send;
}

type Counts = BTreeMap<&'static str, u64>;

/// Checks each recent match once it has finished: confirms its result, fills in a missing one
/// and corrects a wrong one.
#[derive(Default)]
pub struct Verifier {
    /// When Valve last did not have a match, in Unix milliseconds.
    last_missing: HashMap<String, i64>,
}

impl Verifier {
    pub async fn run(
        &mut self,
        database: &Database,
        steam: &SocketClient,
        streamers: &impl Streamers,
    ) {
        if !steam.is_connected() {
            return;
        }
        let mut counts = Counts::new();
        if let Err(error) = self.check(database, steam, streamers, &mut counts).await {
            let error = format!("Could not load matches to verify: {error}");
            log::error("[VERIFY] Verifying recent matches failed", json!({ "error": error }));
        }
        if !counts.is_empty() {
            log::info("[VERIFY] Checked recent matches against Valve", json!(counts));
        }
    }

    async fn check(
        &mut self,
        database: &Database,
        steam: &SocketClient,
        streamers: &impl Streamers,
        counts: &mut Counts,
    ) -> Result<(), Error> {
        let now = Timestamp::now();
        let from = Timestamp::from_millisecond(now.as_millisecond() - CANDIDATE_FOR_MS);
        let range = Range {
            from: &from.map(time::iso).unwrap_or_default(),
            before: &time::iso(now),
            limit: CANDIDATES_PER_RUN,
            unresolved_only: false,
        };
        let now = now.as_millisecond();
        self.last_missing.retain(|_, checked_at| now - *checked_at < CANDIDATE_FOR_MS);
        let mut rows = load(database, range).await?;
        rows.retain(|row| self.is_due(row, streamers, now));
        for (index, row) in rows.iter().take(CHECKS_PER_RUN).enumerate() {
            if index > 0 {
                sleep(SPACING).await;
            }
            let Ok(valve) = ask_valve(steam, &row.match_id).await else {
                *counts.entry("unavailable").or_default() += 1;
                break;
            };
            let Some(valve) = valve else {
                self.last_missing.insert(row.id.clone(), now);
                if age(&row.created_at, now) >= NOT_FOUND_AFTER_MS {
                    mark(database, &row.id, "not_found").await;
                    self.last_missing.remove(&row.id);
                    *counts.entry("not_found").or_default() += 1;
                }
                continue;
            };
            let decision = decide(row, &valve);
            if !apply(database, row, &decision).await {
                continue;
            }
            self.last_missing.remove(&row.id);
            let verification = match &decision {
                Decision::Mark(verification) => verification,
                Decision::Write(correction) => {
                    let row = Match { lobby_type: Some(correction.lobby_type), ..row.clone() };
                    streamers.result_written(&row, correction.won, row.won.is_some()).await;
                    correction.verification
                }
            };
            *counts.entry(verification).or_default() += 1;
        }
        Ok(())
    }

    fn is_due(&self, row: &Match, streamers: &impl Streamers, now: i64) -> bool {
        if streamers.is_playing(&row.user_id, &row.match_id) {
            return false;
        }
        if row.won.is_some() {
            return age(&row.updated_at, now) >= SETTLE_MS;
        }
        self.last_missing.get(&row.id).is_none_or(|checked_at| now - checked_at >= RECHECK_MS)
    }
}

/// Milliseconds since a stored time. An unreadable one counts as new.
fn age(at: &str, now: i64) -> i64 {
    time::parse(at).map_or(0, |at| now - at.as_millisecond())
}

/// Checks all matches in a range of dates. MMR and predictions are left alone, because the
/// streamer may have corrected them since.
pub struct Backfill<'a> {
    pub database: &'a Database,
    pub steam: &'a SocketClient,
    pub since: String,
    pub until: String,
    pub unresolved_only: bool,
    /// Whether to write the results, or only report them.
    pub apply: bool,
    pub spacing: Duration,
    /// How long to wait after a failed request.
    pub retry_after: Duration,
}

#[derive(Debug)]
pub enum BackfillError {
    Database(Error),
    ValveKeepsFailing,
}

impl fmt::Display for BackfillError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => write!(formatter, "Could not load matches to verify: {error}"),
            Self::ValveKeepsFailing => {
                formatter.write_str("Valve requests keep failing; stopping. Rerun to resume.")
            }
        }
    }
}

impl std::error::Error for BackfillError {}

impl Backfill<'_> {
    /// Calls `checked` with each decision, and returns how often each one was made.
    pub async fn run(&self, mut checked: impl FnMut(&Value)) -> Result<Counts, BackfillError> {
        let mut counts = Counts::new();
        let mut cursor = self.since.clone();
        // Pages overlap in time, and in a dry run every match stays unverified.
        let mut seen = std::collections::HashSet::new();
        loop {
            let range = Range {
                from: &cursor,
                before: &self.until,
                limit: PAGE_SIZE,
                unresolved_only: self.unresolved_only,
            };
            let page = load(self.database, range).await.map_err(BackfillError::Database)?;
            let Some(last) = page.last() else { break };
            let next = last.created_at.clone();
            let mut is_new = false;
            for row in &page {
                if seen.contains(&row.id) {
                    continue;
                }
                is_new = true;
                self.check(row, &mut counts, &mut checked).await?;
                seen.insert(row.id.clone());
                sleep(self.spacing).await;
            }
            if !is_new {
                break;
            }
            let fields = json!({ "checked": seen.len(), "cursor": next });
            log::info("[VERIFY] Backfill progress", fields);
            cursor = next;
        }
        counts.insert("checked", seen.len() as u64);
        Ok(counts)
    }

    async fn check(
        &self,
        row: &Match,
        counts: &mut Counts,
        checked: &mut impl FnMut(&Value),
    ) -> Result<(), BackfillError> {
        let mut failures = 0;
        let valve = loop {
            match ask_valve(self.steam, &row.match_id).await {
                Ok(valve) => break valve,
                Err(_) => {
                    failures += 1;
                    if failures >= MAX_FAILURES {
                        return Err(BackfillError::ValveKeepsFailing);
                    }
                    sleep(self.retry_after).await;
                }
            }
        };
        let decision = valve.map_or(Decision::Mark("not_found"), |valve| decide(row, &valve));
        let (verification, won) = match &decision {
            Decision::Mark(verification) => (*verification, row.won),
            Decision::Write(correction) => (correction.verification, Some(correction.won)),
        };
        *counts.entry(verification).or_default() += 1;
        checked(&json!({
            "id": row.id,
            "matchId": row.match_id,
            "previousWon": row.won,
            "userId": row.user_id,
            "verification": verification,
            "won": won
        }));
        if self.apply && !apply(self.database, row, &decision).await {
            *counts.entry("skipped: changed while running").or_default() += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lion is hero 26. The streamer's account is private, so Valve sends it as 0.
    fn stored(changes: Value) -> Match {
        let mut row = json!({
            "hero_name": "npc_dota_hero_lion", "id": "row-1", "matchId": "9053165578",
            "myTeam": "dire", "steam32Id": 433_314_623, "won": null
        });
        row.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        Match::read(&row)
    }

    fn answer(changes: Value) -> Value {
        let mut found = json!({
            "dire_score": 41, "game_mode": 22, "lobby_type": 7, "match_id": "9053165578",
            "match_outcome": 3, "radiant_score": 30,
            "players": [
                { "account_id": 401_880_445, "hero_id": 100, "team_number": 0 },
                { "account_id": 0, "hero_id": 67, "team_number": 0 },
                { "account_id": 0, "hero_id": 26, "team_number": 1 }
            ]
        });
        found.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        json!({ "matches": [found] })
    }

    fn decide_for(row: Value, valve: Value) -> Decision {
        decide(&stored(row), &read_answer(&answer(valve), "9053165578").unwrap())
    }

    #[test]
    fn fills_in_a_missing_result_by_hero() {
        assert_eq!(
            decide_for(json!({}), json!({})),
            Decision::Write(Correction {
                verification: "resolved",
                won: true,
                dire_score: 41,
                game_mode: 22,
                lobby_type: 7,
                radiant_score: 30,
            })
        );
    }

    #[test]
    fn finds_the_streamer_by_account() {
        let players = json!([{ "account_id": 433_314_623, "hero_id": 1, "team_number": 1 }]);
        let decision = decide_for(json!({ "hero_name": null }), json!({ "players": players }));
        assert!(matches!(decision, Decision::Write(Correction { won: true, .. })));
    }

    #[test]
    fn confirms_or_corrects_a_recorded_result() {
        assert_eq!(decide_for(json!({ "won": true }), json!({})), Decision::Mark("confirmed"));
        let decision = decide_for(json!({ "won": false }), json!({}));
        let Decision::Write(correction) = decision else { panic!("{decision:?}") };
        assert_eq!((correction.verification, correction.won), ("corrected", true));
    }

    #[test]
    fn refuses_to_guess() {
        let disagreeing = json!([
            { "account_id": 433_314_623, "hero_id": 1, "team_number": 0 },
            { "account_id": 0, "hero_id": 26, "team_number": 1 }
        ]);
        let same_hero_twice = json!([
            { "account_id": 0, "hero_id": 26, "team_number": 1 },
            { "account_id": 0, "hero_id": 26, "team_number": 1 }
        ]);
        for (row, valve, expected) in [
            (json!({}), json!({ "match_outcome": 65 }), "not_scored"),
            (json!({ "hero_name": "npc_dota_hero_axe" }), json!({}), "team_unknown"),
            (json!({}), json!({ "players": disagreeing }), "team_unknown"),
            (json!({}), json!({ "players": same_hero_twice }), "team_unknown"),
            (json!({ "myTeam": "radiant" }), json!({}), "team_mismatch"),
        ] {
            assert_eq!(decide_for(row, valve), Decision::Mark(expected));
        }
    }

    #[test]
    fn reads_an_id_sent_in_two_halves() {
        let halves = answer(json!({ "match_id": { "high": 2, "low": 463_230_986 } }));
        assert!(read_answer(&halves, "9053165578").is_some());
        let negative = json!({ "high": 1, "low": -1 });
        assert_eq!(read_match_id(&negative).as_deref(), Some("8589934591"));
    }

    #[test]
    fn ignores_other_answers() {
        assert!(read_answer(&answer(json!({ "match_id": "1" })), "9053165578").is_none());
        assert!(read_answer(&answer(json!({ "players": null })), "9053165578").is_none());
        assert!(read_answer(&json!({ "matches": [] }), "9053165578").is_none());
        assert!(read_answer(&Value::Null, "9053165578").is_none());
    }
}
