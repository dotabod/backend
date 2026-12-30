//! `!won` and `!lost`. Port of `manual-resolution-handler.ts`.

use std::sync::Arc;

use dotabod_common::log;
use serde_json::{json, Value};

use super::answers::Ask;
use crate::app::App;
use crate::bets::Team;
use crate::channel::Channel;
use crate::error::Error;

/// Sets the result of a match by its ID, of the match that the streamer left early, or of the
/// latest one. Returns the answer for the moderator `by`.
pub async fn resolve(
    app: &Arc<App>,
    channel: &Arc<Channel>,
    ask: &Ask<'_>,
    by: &str,
    won: bool,
) -> Result<String, Error> {
    let typed = ask.args.first().map(|typed| typed.trim()).filter(|typed| !typed.is_empty());
    if let Some(match_id) = typed {
        if !match_id.bytes().all(|digit| digit.is_ascii_digit()) {
            let options = json!({ "emote": "PauseChamp", "matchId": match_id });
            return Ok(ask.t("bets.retroactiveMatchNotFound", options));
        }
        return Ok(app.resolve_match(channel, match_id, won, by).await?);
    }
    let outcome = if won { "won" } else { "lost" };
    Ok(match latest(app, channel, ask, by, won).await {
        Ok(Some(answer)) => answer,
        Ok(None) => ask.t("bets.manualResolutionError", json!({ "emote": "PauseChamp" })),
        Err(error) => {
            let fields = json!({ "channel": ask.streamer.name, "error": error.to_string() });
            let message = format!("[BETS] Error in manual resolution command ({outcome})");
            log::error(&message, fields);
            ask.t("bets.manualResolutionError", json!({ "emote": "PauseChamp" }))
        }
    })
}

/// `None` if the stored match cannot be used, which is already logged.
async fn latest(
    app: &Arc<App>,
    channel: &Arc<Channel>,
    ask: &Ask<'_>,
    by: &str,
    won: bool,
) -> Result<Option<String>, Error> {
    let streamer = ask.streamer;
    let pending_key = format!("{}:pendingManualResolution", streamer.token);
    let Some(pending) = app.store.get(&pending_key).await?.filter(|text| !text.is_empty()) else {
        let recent = app.resolved_matches(streamer, 1, ask.current.match_id()).await;
        return Ok(Some(match recent.first() {
            Some(recent) => app.resolve_match(channel, &recent.match_id, won, by).await?,
            None => ask.t("bets.noPendingResolution", json!({ "emote": "PauseChamp" })),
        }));
    };
    let outcome = if won { "won" } else { "lost" };
    let pending: Value = serde_json::from_str(&pending).unwrap_or_default();
    let Some(match_id) = pending["matchId"].as_str().filter(|id| !id.is_empty()) else {
        let fields = json!({ "channel": streamer.name, "error": "unreadable pending match" });
        let message = format!("[BETS] Error in manual resolution command ({outcome})");
        log::error(&message, fields);
        return Ok(None);
    };
    let fields = json!({ "matchId": match_id, "name": streamer.name, "resolvedBy": by });
    log::info(&format!("[BETS] Manual resolution requested - {outcome}"), fields);
    let team = app.store.get(&format!("{}:playingTeam", streamer.token)).await?;
    let Some(team) = team.as_deref().and_then(Team::parse) else {
        let fields = json!({ "matchId": match_id, "name": streamer.name });
        log::error("[BETS] Could not determine team for manual resolution", fields);
        return Ok(None);
    };
    let details = app.match_details(match_id).await;
    app.store.delete(&[pending_key]).await?;
    let winner = if won { team } else { team.other() };
    app.close_bets(channel, Some(winner), details.as_ref()).await;
    let options = json!({ "context": outcome, "matchId": match_id, "username": by });
    Ok(Some(ask.t("bets.manualResolutionSuccess", options)))
}
