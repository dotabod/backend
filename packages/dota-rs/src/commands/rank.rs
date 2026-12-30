//! `!mmr`. Port of `mmr.ts`.

use dotabod_common::log;
use serde_json::json;

use super::answers::{Ask, FEATURES_URL};
use super::rooms::VERIFY_URL;
use super::song::Moderator;
use crate::app::App;
use crate::ranks;

/// The text, and whether it replies to the viewer. `None` if there is nothing to say.
pub async fn answer(
    app: &App,
    ask: &Ask<'_>,
    channel: &str,
    moderator: &impl Moderator,
) -> Option<(String, bool)> {
    if let Some(typed) = ask.args.first() {
        let typed = typed.to_lowercase();
        return Some(viewer(app, ask, typed.strip_prefix('@').unwrap_or(&typed), moderator).await);
    }
    // Admins get this far even if the command is switched off.
    if !ask.streamer.is_on("commandMmr") {
        return None;
    }
    streamer(app, ask, channel).await.map(|text| (text, true))
}

async fn viewer(
    app: &App,
    ask: &Ask<'_>,
    name: &str,
    moderator: &impl Moderator,
) -> (String, bool) {
    let Some(profile) = app.rank_profile(name).await else {
        let shown = moderator.moderate(name).await.filter(|shown| !shown.is_empty());
        let shown = shown.unwrap_or_else(|| name.to_owned());
        let options = json!({ "url": VERIFY_URL, "username": shown });
        return (ask.t("chattersRankUnknown", options), false);
    };
    let mut rank = ranks::title(profile.tier);
    if profile.leaderboard_rank > 0 {
        rank += &format!(" #{}", profile.leaderboard_rank);
    }
    (ask.t("chattersRank", json!({ "rank": rank, "username": name })), true)
}

async fn streamer(app: &App, ask: &Ask<'_>, channel: &str) -> Option<String> {
    let streamer = ask.streamer;
    let unknown = || {
        let name = channel.trim_start_matches('#').to_lowercase();
        ask.t("uknownMmr", json!({ "channel": name, "url": FEATURES_URL }))
    };
    let (mmr, steam_id, has_name) = if streamer.accounts.is_empty() {
        if streamer.mmr == 0.0 {
            return Some(unknown());
        }
        (streamer.mmr, streamer.steam_id, true)
    } else {
        let mut accounts = streamer.accounts.iter();
        let current = accounts.find(|account| Some(account.steam_id) == streamer.steam_id);
        let Some(current) = current else { return Some(ask.no_steam_account()) };
        (current.mmr, Some(current.steam_id), current.has_name)
    };
    let show_mmr = streamer.is_on("showRankMmr");
    match app.describe_rank(&streamer.locale, mmr, steam_id, show_mmr).await {
        Ok(None) => Some(unknown()),
        Ok(Some(text)) if text.is_empty() => None,
        Ok(Some(text)) => Some(if has_name { text } else { unknown() }),
        Err(error) => {
            let fields = json!({ "channel": channel, "error": error.to_string() });
            log::error("[MMR] Failed to get rank description", fields);
            None
        }
    }
}
