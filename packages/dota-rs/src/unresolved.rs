//! Matches of the current stream without a result, and the reminder to moderators about them.
//! Port of `unresolved-matches.ts` and part of `remind-unresolved-matches.ts`.

use dotabod_common::database::{Database, Error};
use dotabod_common::time;
use jiff::{SignedDuration, Timestamp};
use redis::RedisResult;
use serde_json::Value;

use crate::heroes;
use crate::store::Store;

const LIMIT: &str = "10";
const COLUMNS: &str = "matchId,hero_name,kda,radiant_score,dire_score,created_at,updated_at";
/// Moderators already get a message when the streamer disconnects, so this one comes later.
const REMIND_AFTER: SignedDuration = SignedDuration::from_mins(10);
/// Longer than any stream.
const REMEMBER_SECONDS: u64 = 24 * 60 * 60;

pub struct Unresolved {
    pub match_id: String,
    row: Value,
}

/// Newest first. `current_match` is still being played, so it is left out.
pub async fn load(
    database: &Database,
    token: &str,
    current_match: &str,
    since: Timestamp,
) -> Result<Vec<Unresolved>, Error> {
    let conditions = [
        format!("eq.{token}"),
        format!("neq.{current_match}"),
        format!("gte.{}", time::iso(since)),
    ];
    let query = [
        ("select", COLUMNS),
        ("userId", &conditions[0]),
        ("won", "is.null"),
        ("matchId", &conditions[1]),
        ("created_at", &conditions[2]),
        ("order", "created_at.desc"),
        ("limit", LIMIT),
    ];
    let rows = database.select("matches", &query).await?;
    let read = |row: Value| Some(Unresolved { match_id: row["matchId"].as_str()?.to_owned(), row });
    Ok(rows.into_iter().filter_map(read).collect())
}

impl Unresolved {
    /// `row` holds the columns of the match.
    pub fn new(match_id: &str, row: Value) -> Self {
        Self { match_id: match_id.to_owned(), row }
    }

    fn ended_at(&self) -> Option<Timestamp> {
        let text = |key: &str| self.row[key].as_str().filter(|text| !text.is_empty());
        time::parse(text("updated_at").or_else(|| text("created_at"))?)
    }

    /// Such as `8821007388 (Dark Seer, 4/2/7, 32-28, 41:12, ~15m ago)`.
    pub fn describe(&self, now: Timestamp) -> String {
        let hero = self.row["hero_name"].as_str();
        let hero = hero.and_then(|key| heroes::display_name(key).or(Some(key.to_owned().into())));
        let mut parts = vec![hero.map_or_else(|| "Unknown".to_owned(), Into::into)];
        let kda = &self.row["kda"];
        let stats = ["kills", "deaths", "assists"].map(|key| kda[key].as_f64());
        if stats.iter().any(Option::is_some) {
            parts.push(stats.map(|stat| stat.unwrap_or_default().to_string()).join("/"));
        }
        let scores = ["radiant_score", "dire_score"].map(|key| self.row[key].as_f64());
        if let [Some(radiant), Some(dire)] = scores {
            parts.push(format!("{radiant}-{dire}"));
        }
        if let Some(seconds) = kda["duration"].as_f64() {
            let seconds = seconds.max(0.0) as u64;
            parts.push(format!("{}:{:02}", seconds / 60, seconds % 60));
        }
        parts.extend(self.ended_at().map(|at| format!("~{}", time_ago(at, now))));
        format!("{} ({})", self.match_id, parts.join(", "))
    }
}

pub fn time_ago(at: Timestamp, now: Timestamp) -> String {
    let minutes = now.duration_since(at).as_mins().max(0);
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes}m ago"),
        (hours, 0) => format!("{hours}h ago"),
        (hours, minutes) => format!("{hours}h {minutes}m ago"),
    }
}

fn reminded_key(token: &str, match_id: &str) -> String {
    format!("{token}:{match_id}:unresolvedReminderSent")
}

/// Keeps the matches that ended a while ago and that nobody was reminded of yet.
pub async fn due(
    store: &Store,
    token: &str,
    matches: Vec<Unresolved>,
    now: Timestamp,
) -> RedisResult<Vec<Unresolved>> {
    let mut due = Vec::new();
    for unresolved in matches {
        let ended_at = unresolved.ended_at();
        if ended_at.is_none_or(|at| now.duration_since(at) < REMIND_AFTER) {
            continue;
        }
        let reminded = store.get(&reminded_key(token, &unresolved.match_id)).await?;
        if reminded.is_none_or(|text| text.is_empty()) {
            due.push(unresolved);
        }
    }
    Ok(due)
}

/// Each match gets one reminder. Also used for matches that can never be resolved.
pub async fn mark_reminded(store: &Store, token: &str, match_id: &str) -> RedisResult<()> {
    store.set_for(&reminded_key(token, match_id), REMEMBER_SECONDS, "1").await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn describe(changes: Value) -> String {
        let mut row = json!({
            "created_at": "2026-05-22T11:00:00.000Z", "dire_score": 28,
            "hero_name": "npc_dota_hero_dark_seer",
            "kda": { "assists": 7, "deaths": 2, "duration": 2472, "kills": 4 },
            "radiant_score": 32, "updated_at": "2026-05-22T11:45:00.000Z"
        });
        row.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
        Unresolved { match_id: "8821007388".to_owned(), row }
            .describe("2026-05-22T12:00:00Z".parse().unwrap())
    }

    #[test]
    fn describes_what_is_known_about_a_match() {
        let no_length = json!({ "kda": { "assists": 7, "deaths": 2, "kills": 4 } });
        for (changes, expected) in [
            (json!({}), "Dark Seer, 4/2/7, 32-28, 41:12, ~15m ago"),
            (json!({ "kda": null }), "Dark Seer, 32-28, ~15m ago"),
            (json!({ "radiant_score": null }), "Dark Seer, 4/2/7, 41:12, ~15m ago"),
            (no_length, "Dark Seer, 4/2/7, 32-28, ~15m ago"),
            (json!({ "updated_at": "" }), "Dark Seer, 4/2/7, 32-28, 41:12, ~1h ago"),
            (json!({ "hero_name": null, "kda": null }), "Unknown, 32-28, ~15m ago"),
            (json!({ "kda": null, "updated_at": "garbage" }), "Dark Seer, 32-28"),
        ] {
            assert_eq!(describe(changes), format!("8821007388 ({expected})"));
        }
    }

    #[test]
    fn rounds_times_down() {
        let now = "2026-05-22T12:00:00Z".parse().unwrap();
        for (at, expected) in [
            ("2026-05-22T11:58:30Z", "1m ago"),
            ("2026-05-22T10:23:00Z", "1h 37m ago"),
            ("2026-05-22T10:00:00Z", "2h ago"),
            ("2026-05-22T12:05:00Z", "0m ago"),
        ] {
            assert_eq!(time_ago(at.parse().unwrap(), now), expected);
        }
    }
}
