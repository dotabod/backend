//! What the database knows about Twitch accounts.

use dotabod_common::database::Error;
use dotabod_common::log;
use serde_json::json;

use crate::Events;

// The database returns at most 1000 rows. Continuing after the last ID keeps each page cheap, and
// an account that changes in the meantime cannot shift others across a page boundary.
const PAGE: &str = "1000";

impl Events {
    /// The Twitch IDs of everyone who uses the bot and does not have to sign in again.
    pub(crate) async fn account_ids(&self) -> Result<Vec<Box<str>>, Error> {
        log::info("[TWITCHSETUP] Running getAccountIds", json!({}));
        let mut ids: Vec<Box<str>> = vec![];
        loop {
            let after = ids.last().map(|id| format!("gt.{id}"));
            let mut query = vec![
                ("select", "providerAccountId"),
                ("provider", "eq.twitch"),
                ("requires_refresh", "neq.true"),
                ("scope", "ilike.%channel:bot%"),
                ("order", "providerAccountId.asc"),
                ("limit", PAGE),
            ];
            query.extend(after.as_deref().map(|after| ("providerAccountId", after)));
            let rows = self.database.select("accounts", &query).await.inspect_err(|error| {
                log::error(
                    "[TWITCHEVENTS] getAccountIds query failed",
                    json!({ "error": error.to_string() }),
                );
            })?;
            let count = ids.len();
            let found = rows.iter().filter_map(|row| row["providerAccountId"].as_str());
            ids.extend(found.filter(|id| !id.is_empty()).map(Box::from));
            // A short page may only mean that the server returns fewer rows than asked for.
            if ids.len() == count {
                break;
            }
        }
        log::info(&format!("[TWITCHEVENTS] joining {} channels", ids.len()), json!({}));
        Ok(ids)
    }

    pub(crate) async fn user_id(&self, twitch_id: &str) -> Result<Option<String>, Error> {
        let twitch_id = format!("eq.{twitch_id}");
        self.account("userId", ("providerAccountId", &twitch_id)).await
    }

    pub(crate) async fn twitch_id(&self, user_id: &str) -> Result<Option<String>, Error> {
        self.account("providerAccountId", ("userId", &format!("eq.{user_id}"))).await
    }

    async fn account(&self, column: &str, filter: (&str, &str)) -> Result<Option<String>, Error> {
        let query = [("select", column), ("provider", "eq.twitch"), filter];
        let rows = self.database.select("accounts", &query).await?;
        let value = rows.first().and_then(|row| row[column].as_str());
        Ok(value.filter(|value| !value.is_empty()).map(str::to_owned))
    }

    /// The saved reason if the bot is turned off for a user. It is empty if none was saved.
    pub(crate) async fn disabled(&self, user_id: &str) -> Result<Option<String>, Error> {
        let user = format!("eq.{user_id}");
        let query = [
            ("select", "value,disable_reason"),
            ("userId", user.as_str()),
            ("key", "eq.commandDisable"),
        ];
        let rows = self.database.select("settings", &query).await?;
        let disabled = rows.iter().find(|row| row["value"] == true);
        Ok(disabled.map(|row| row["disable_reason"].as_str().unwrap_or_default().to_owned()))
    }
}
