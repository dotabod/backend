//! Twitch predictions about the match. Port of `open-twitch-bet.ts`, `close-twitch-bet.ts` and
//! `refund-twitch-bets.ts`.

use std::borrow::Cow;

use dotabod_common::twitch::{Error, Prediction};
use dotabod_common::{disable, log, time};
use jiff::Timestamp;
use serde_json::{json, Value};

use crate::app::App;
use crate::commands::number::parse_number;
use crate::settings::Settings;
use crate::streamer::{Gate, Streamer};

const TITLE_LIMIT: usize = 45;
const OUTCOME_LIMIT: usize = 25;
const DEFAULT_SECONDS: u32 = 240;
/// Far enough back to find the prediction of an earlier match.
const HISTORY: u8 = 10;

impl App {
    /// Opens a prediction and returns its ID. `None` if the streamer has to do something first,
    /// which they were told. Other failures are already logged.
    pub(crate) async fn open_prediction(
        &self,
        streamer: &Streamer,
        hero: &str,
        match_id: &str,
    ) -> Result<Option<String>, Error> {
        let id = &streamer.twitch_id;
        let fields = json!({ "heroName": hero, "twitchId": id });
        log::info("[PREDICT] [BETS] Opening twitch bet", fields.clone());
        let info = streamer.settings.get("betsInfo", streamer.subscription.as_ref());
        let defaults = Settings::default().raw("betsInfo");
        let text = async |part: &str, limit: usize| {
            let options = json!({ "heroName": hero });
            let usual = || self.t(streamer, &format!("predictions.{part}"), options.clone());
            let text = match info[part].as_str().filter(|_| info[part] != defaults[part]) {
                Some(own) => own.replacen("[heroname]", hero, 1),
                None => usual(),
            };
            let text = self.moderator.moderate(&text).await;
            cut(if text.is_empty() { usual() } else { text }, limit)
        };
        let title = text("title", TITLE_LIMIT).await;
        let (yes, no) = (text("yes", OUTCOME_LIMIT).await, text("no", OUTCOME_LIMIT).await);

        let marker = format!("Predictions opened for {hero} on match {match_id}");
        self.mark_stream(id, &marker, "open").await;
        let seconds = lock_after(&info["duration"]);
        match self.twitch.create_prediction(id, &title, [&yes, &no], seconds).await {
            Ok(prediction) => Ok(Some(prediction.id)),
            Err(Error::PredictionActive) => Err(Error::PredictionActive),
            Err(Error::SignInRequired) => {
                self.require_sign_in(id).await;
                log::info("[PREDICT] [BETS] User context disabled for", fields);
                Ok(None)
            }
            Err(error) if error.message().contains("channel points not enabled") => {
                let metadata = json!({
                    "additional_info": "Betting disabled due to repeated API failures",
                    "api_endpoint": "Twitch Predictions API",
                    "error_message": "Channel points not enabled",
                    "error_type": "twitch_betting_api_failure"
                });
                let reason = disable::Reason::ApiError;
                // A failure is already logged.
                let _ = disable::disable_setting(
                    &self.database,
                    &streamer.token,
                    "bets",
                    reason,
                    metadata,
                )
                .await;
                log::info("[PREDICT] [BETS] Channel points not enabled for", fields);
                Ok(None)
            }
            Err(error) if error.message().contains("refresh token") => {
                let options = json!({ "channel": format!("@{}", streamer.name) });
                self.say_now(streamer, Gate::None, &self.t(streamer, "bets.error", options));
                self.require_sign_in(id).await;
                Ok(None)
            }
            Err(error) => {
                let mut fields = fields;
                fields["error"] = error.to_string().into();
                log::error("[PREDICT] [BETS] Failed to open twitch bet", fields);
                Err(error)
            }
        }
    }

    /// Pays out the prediction of a match that just ended.
    pub(crate) async fn close_prediction(
        &self,
        streamer: &Streamer,
        prediction_id: &str,
        match_id: &str,
        won: bool,
    ) {
        let id = &streamer.twitch_id;
        let outcome = if won { "won" } else { "lost" };
        let marker = format!("Predictions closed, {outcome} on match {match_id}");
        self.mark_stream(id, &marker, "close").await;
        let latest = match self.twitch.predictions(id, 1).await {
            Ok(predictions) => predictions.into_iter().next(),
            Err(error) => {
                let fields = json!({ "error": error.to_string(), "token": id });
                log::error("[BETS] Could not get predictions", fields);
                return;
            }
        };
        // The streamer can end the prediction and start one about something else.
        let Some(prediction) = latest.filter(|latest| latest.id == prediction_id) else {
            log::info("[PREDICT] Close bets - no predictions found", json!({ "token": id }));
            return;
        };
        if !prediction.is_open() {
            let fields =
                json!({ "matchId": match_id, "status": prediction.status, "twitchId": id });
            log::info("[BETS] Skipping ended prediction", fields);
            return;
        }
        if let Err(error) = self.pay_out(streamer, &prediction, match_id, won).await {
            let fields = json!({ "error": error.to_string(), "token": id });
            log::error("[BETS] Could not resolve prediction", fields);
        }
    }

    /// Closes one prediction, which may not be the latest. Returns whether that worked.
    pub async fn close_prediction_by_id(
        &self,
        streamer: &Streamer,
        prediction_id: &str,
        match_id: &str,
        won: bool,
    ) -> bool {
        let id = &streamer.twitch_id;
        let mut fields =
            json!({ "matchId": match_id, "predictionId": prediction_id, "twitchId": id });
        let found = match self.twitch.predictions(id, HISTORY).await {
            Ok(predictions) => predictions.into_iter().find(|one| one.id == prediction_id),
            Err(error) => {
                fields["error"] = error.to_string().into();
                let message = "[BETS] Retroactive resolution - could not resolve prediction";
                log::info(message, fields);
                return false;
            }
        };
        let Some(prediction) = found.filter(Prediction::is_open) else {
            let message = "[BETS] Retroactive resolution - no open prediction with this ID";
            log::info(message, fields);
            return false;
        };
        match self.pay_out(streamer, &prediction, match_id, won).await {
            Ok(()) => {
                fields["won"] = won.into();
                let message = "[BETS] Retroactive resolution - prediction resolved successfully";
                log::info(message, fields);
                true
            }
            Err(error) => {
                fields["error"] = error.to_string().into();
                let message = "[BETS] Retroactive resolution - could not resolve prediction";
                log::info(message, fields);
                false
            }
        }
    }

    /// Refunds instead if the streamer wants that when nobody bet on one side.
    async fn pay_out(
        &self,
        streamer: &Streamer,
        prediction: &Prediction,
        match_id: &str,
        won: bool,
    ) -> Result<(), Error> {
        let id = &streamer.twitch_id;
        let [win, loss] = prediction.outcomes.as_slice() else {
            return Err(Error::Unreadable("predictions"));
        };
        if streamer.is_on("discardZeroBets") && (win.users == 0 || loss.users == 0) {
            let fields = json!({
                "lossOutcomeUsers": loss.users, "matchId": match_id, "twitchId": id,
                "wonOutcomeUsers": win.users
            });
            let message = "[PREDICT] [BETS] Refunding prediction - zero predictions on one side";
            log::info(message, fields);
            return self.twitch.cancel_prediction(id, &prediction.id).await;
        }
        let outcome = if won { win } else { loss };
        self.twitch.resolve_prediction(id, &prediction.id, &outcome.id).await
    }

    /// Returns all points of a prediction that is still open. Returns whether that worked.
    pub(crate) async fn refund(&self, twitch_id: &str, prediction_id: &str) -> bool {
        let fields = json!({ "predictionId": prediction_id, "twitchId": twitch_id });
        let refunded = async {
            let predictions = self.twitch.predictions(twitch_id, HISTORY).await?;
            let Some(found) = predictions.iter().find(|one| one.id == prediction_id) else {
                let message = "[PREDICT] Specific prediction not found in recent list";
                log::info(message, fields.clone());
                return Ok(false);
            };
            if !found.is_open() {
                let message = "[PREDICT] Cannot refund prediction - already resolved or canceled";
                log::info(message, fields.clone());
                return Ok(false);
            }
            log::info("[PREDICT] Refunding prediction", fields.clone());
            self.twitch.cancel_prediction(twitch_id, prediction_id).await.map(|()| true)
        };
        refunded.await.unwrap_or_else(|error: Error| {
            let fields = json!({ "error": error.to_string(), "twitchId": twitch_id });
            log::error("[PREDICT] Error refunding twitch bet", fields);
            false
        })
    }

    async fn mark_stream(&self, twitch_id: &str, text: &str, when: &str) {
        match self.twitch.create_marker(twitch_id, text).await {
            Ok(()) => {}
            Err(Error::StreamNotLive) => {
                let message =
                    format!("[PREDICT] [BETS] Skipped stream marker ({when}) — channel offline");
                log::info(&message, json!({ "twitchId": twitch_id }));
            }
            Err(error) => {
                let message = format!("[PREDICT] [BETS] Failed to create stream marker ({when})");
                let fields = json!({ "error": error.to_string(), "twitchId": twitch_id });
                log::error(&message, fields);
            }
        }
    }

    async fn require_sign_in(&self, twitch_id: &str) {
        let account = format!("eq.{twitch_id}");
        let query =
            [("providerAccountId", account.as_str()), ("provider", "eq.twitch"), ("select", "id")];
        let changes: Value =
            json!({ "requires_refresh": true, "updated_at": time::iso(Timestamp::now()) });
        if let Err(error) = self.database.update("accounts", &query, &changes).await {
            let fields = json!({ "error": error.to_string(), "twitchId": twitch_id });
            log::error("[PREDICT] [BETS] Could not ask for a new sign-in", fields);
        }
    }
}

/// How many seconds a prediction is open. The dashboard stores this as a number or as text.
fn lock_after(duration: &Value) -> u32 {
    let seconds = duration.as_f64().or_else(|| parse_number(duration.as_str()?));
    seconds.filter(|n| (30.0..=1800.0).contains(n)).map_or(DEFAULT_SECONDS, |n| n as u32)
}

/// Shortens a text to what Twitch accepts, counted like JavaScript does.
fn cut(text: String, limit: usize) -> String {
    let mut units = 0;
    let fits = |c: &char| {
        units += c.len_utf16();
        units <= limit
    };
    let kept: Cow<'_, str> = text.chars().take_while(fits).collect();
    kept.into_owned()
}

#[cfg(test)]
mod tests {
    use super::{cut, lock_after};
    use serde_json::json;

    #[test]
    fn reads_how_long_a_prediction_is_open() {
        assert_eq!(lock_after(&json!(90)), 90);
        // The dashboard stores some of them as text.
        assert_eq!(lock_after(&json!("120")), 120);
        for unusable in [json!(29), json!("1801"), json!(""), json!("soon"), json!(null)] {
            assert_eq!(lock_after(&unusable), 240, "{unusable}");
        }
    }

    #[test]
    fn cuts_between_characters() {
        assert_eq!(cut("abc".to_owned(), 3), "abc");
        assert_eq!(cut("abcd".to_owned(), 3), "abc");
        assert_eq!(cut("a😀b".to_owned(), 2), "a");
        assert_eq!(cut("a😀b".to_owned(), 3), "a😀");
    }
}
