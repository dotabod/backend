//! Results given by moderators or by Valve after a match. Port of `resolve-match.ts`.

use std::sync::Arc;
use std::time::Duration;

use dotabod_common::{database, log, time};
use jiff::Timestamp;
use serde_json::{json, Value};

use crate::app::App;
use crate::channel::Channel;
use crate::mmr::MmrChange;
use crate::record::{session_start, PARTY_MMR, RANKED, SOLO_MMR};
use crate::streamer::Streamer;

const STEAM_TIMEOUT: Duration = Duration::from_secs(15);
const ALL_PICK: u64 = 22;

/// A match of this stream that has a result.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub match_id: String,
    pub hero_name: Option<String>,
    pub won: bool,
}

impl App {
    /// Sets or corrects the result of an earlier match of this stream. Returns the answer for the
    /// moderator `by`.
    pub async fn resolve_match(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        match_id: &str,
        won: bool,
        by: &str,
    ) -> Result<String, database::Error> {
        let view = channel.view();
        let streamer = &view.streamer;
        if view.match_id() == Some(match_id) {
            return Ok(self.t(streamer, "bets.cannotResolveCurrentMatch", Value::Null));
        }
        let (user, id) = (format!("eq.{}", streamer.token), format!("eq.{match_id}"));
        let since = format!("gte.{}", time::iso(session_start(streamer)));
        let own = [("matchId", id.as_str()), ("userId", user.as_str())];
        let columns = "id,predictionId,steam32Id,lobby_type,is_party,won";
        let recent = [&own[..], &[("created_at", &since), ("select", columns)]].concat();
        let found = self.database.select("matches", &recent).await?.into_iter().next();
        let mut fields = json!({
            "matchId": match_id, "name": streamer.name,
            "previousWon": found.as_ref().map(|row| &row["won"]), "resolvedBy": by, "won": won
        });
        log::info("[BETS] Retroactive resolution requested", fields.clone());
        let options = json!({ "emote": "PauseChamp", "matchId": match_id });
        let Some(row) = found else {
            let older = [&own[..], &[("select", "id")]].concat();
            let is_older = !self.database.select("matches", &older).await?.is_empty();
            let key = if is_older {
                "bets.retroactiveMatchExpired"
            } else {
                "bets.retroactiveMatchNotFound"
            };
            return Ok(self.t(streamer, key, options));
        };
        let context = if won { "won" } else { "lost" };
        let previous = row["won"].as_bool();
        if previous == Some(won) {
            let options =
                json!({ "context": context, "emote": "PauseChamp", "matchId": match_id });
            return Ok(self.t(streamer, "bets.retroactiveAlreadyMatches", options));
        }
        let is_correction = previous.is_some();
        let mut changes = json!({ "updated_at": time::iso(Timestamp::now()), "won": won });
        let mut lobby_type = row["lobby_type"].as_i64();
        // Steam forgets older matches, so a correction leaves the other columns alone.
        if !is_correction {
            let details = self.match_details(match_id).await.unwrap_or_default();
            let valve = &details["matches"][0];
            lobby_type = valve["lobby_type"].as_i64().or(lobby_type);
            changes["dire_score"] = valve["dire_score"].clone();
            changes["radiant_score"] = valve["radiant_score"].clone();
            changes["game_mode"] = valve["game_mode"].as_u64().unwrap_or(ALL_PICK).into();
            changes["lobby_type"] = lobby_type.unwrap_or(RANKED).into();
        }
        let row_id = format!("eq.{}", row["id"].as_str().unwrap_or_default());
        let query = [("id", row_id.as_str()), ("select", "id")];
        self.database.update("matches", &query, &changes).await?;

        let steam_id = row["steam32Id"].as_u64().and_then(|id| u32::try_from(id).ok());
        if let Some(steam_id) = steam_id.filter(|id| *id != 0 && lobby_type.unwrap_or(RANKED) == RANKED)
        {
            let size = if row["is_party"] == true { PARTY_MMR } else { SOLO_MMR };
            // The opposite result was already counted.
            let size = if is_correction { size * 2.0 } else { size };
            let account = streamer.accounts.iter().find(|account| account.steam_id == steam_id);
            let current = account.map_or(streamer.mmr, |account| account.mmr);
            let change = MmrChange {
                token: &streamer.token,
                steam_id: Some(steam_id),
                current,
                new: current + if won { size } else { -size },
                force: false,
                tell_chat: false,
            };
            if let Err(error) = self.update_mmr(change).await {
                let fields = json!({ "error": error.to_string(), "matchId": match_id });
                log::error("[MMR] Could not store the new MMR", fields);
            }
        }
        // Twitch does not let a paid out prediction be changed.
        let prediction = row["predictionId"].as_str().filter(|id| !is_correction && !id.is_empty());
        if let Some(prediction) = prediction {
            self.close_prediction_by_id(streamer, prediction, match_id, won).await;
        }
        self.send_record(channel, false);
        fields["isCorrection"] = is_correction.into();
        log::info("[BETS] Retroactive resolution completed successfully", fields);
        let key = if is_correction {
            "bets.retroactiveCorrection"
        } else {
            "bets.retroactiveResolutionSuccess"
        };
        let options = json!({ "context": context, "matchId": match_id, "username": by });
        Ok(self.t(streamer, key, options))
    }

    /// The newest first. Leaves out `except`.
    pub async fn resolved_matches(
        &self,
        streamer: &Streamer,
        limit: u32,
        except: Option<&str>,
    ) -> Vec<Resolved> {
        let conditions = [
            format!("eq.{}", streamer.token),
            format!("gte.{}", time::iso(session_start(streamer))),
            limit.to_string(),
            format!("neq.{}", except.unwrap_or_default()),
        ];
        let [user, since, limit, except] = conditions.each_ref().map(String::as_str);
        let query = [
            ("select", "matchId,hero_name,won"),
            ("userId", user),
            ("won", "not.is.null"),
            ("created_at", since),
            ("matchId", except),
            ("order", "created_at.desc"),
            ("limit", limit),
        ];
        let rows = match self.database.select("matches", &query).await {
            Ok(rows) => rows,
            Err(error) => {
                let fields = json!({ "error": error.to_string(), "userId": streamer.token });
                log::warn("[BETS] findResolvedMatchesInSession query failed", fields);
                return Vec::new();
            }
        };
        let read = |row: &Value| {
            Some(Resolved {
                match_id: row["matchId"].as_str()?.to_owned(),
                hero_name: row["hero_name"].as_str().map(str::to_owned),
                won: row["won"].as_bool()?,
            })
        };
        rows.iter().filter_map(read).collect()
    }

    /// Steam's short summary of a match, or `None` if it has none.
    pub async fn match_details(&self, match_id: &str) -> Option<Value> {
        let request = json!({ "match_id": match_id.parse::<u64>().ok()? });
        let answer = self.steam.request("getMatchMinimalDetails", [request], STEAM_TIMEOUT).await;
        answer
            .inspect_err(|error| {
                let fields = json!({ "error": error.to_string(), "matchId": match_id });
                let message = "[BETS] Could not get match details for retroactive resolution";
                log::info(message, fields);
            })
            .ok()
    }
}
