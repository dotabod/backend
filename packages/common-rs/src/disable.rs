//! Records why the bot or one of its features was turned off, for the dashboard. Port of
//! `disableReason`.

use jiff::Timestamp;
use serde_json::{json, Value};

use crate::database::{Database, Error};
use crate::{log, time};

const BOT: &str = "commandDisable";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reason {
    AccountSharing,
    ApiError,
    BotBanned,
    ChatPermissionDenied,
    ManualDisable,
    TokenRevoked,
}

impl Reason {
    /// As the database spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AccountSharing => "ACCOUNT_SHARING",
            Self::ApiError => "API_ERROR",
            Self::BotBanned => "BOT_BANNED",
            Self::ChatPermissionDenied => "CHAT_PERMISSION_DENIED",
            Self::ManualDisable => "MANUAL_DISABLE",
            Self::TokenRevoked => "TOKEN_REVOKED",
        }
    }
}

/// Turns the bot off for a user. The error is already logged, so callers may ignore it.
pub async fn disable(
    database: &Database,
    user_id: &str,
    reason: Reason,
    metadata: Value,
) -> Result<(), Error> {
    // The setting says whether commands are off, so here `true` turns something off.
    turn_off(database, user_id, BOT, true, reason, metadata).await
}

/// Turns the bot on again. With a reason, only notifications about that reason are resolved.
/// `automatic` tells that the user did not ask for it.
pub async fn enable(database: &Database, user_id: &str, reason: Option<Reason>, automatic: bool) {
    let reason = reason.map(Reason::as_str);
    let mut fields = json!({ "reason": reason, "settingKey": BOT, "userId": user_id });
    match turn_on(database, user_id, reason, automatic).await {
        Ok(()) => log::info("[DISABLE_REASON] Resolved disable reason", fields),
        Err(error) => {
            fields["error"] = error.to_string().into();
            log::error("[DISABLE_REASON] Failed to resolve disable reason", fields);
        }
    }
}

/// Turns off any other setting, such as `bets`. The error is already logged.
pub async fn disable_setting(
    database: &Database,
    user_id: &str,
    setting: &str,
    reason: Reason,
    metadata: Value,
) -> Result<(), Error> {
    turn_off(database, user_id, setting, false, reason, metadata).await
}

/// Tells the user about a problem with the bot without turning it off.
pub async fn notify(database: &Database, user_id: &str, reason: Reason, metadata: Value) {
    record(database, user_id, BOT, reason, metadata).await;
}

async fn turn_off(
    database: &Database,
    user_id: &str,
    setting: &str,
    value: bool,
    reason: Reason,
    metadata: Value,
) -> Result<(), Error> {
    let now = time::iso(Timestamp::now());
    let row = json!({
        "auto_disabled_at": now,
        "auto_disabled_by": "system",
        "disable_metadata": metadata,
        "disable_reason": reason.as_str(),
        "key": setting,
        "updated_at": now,
        "userId": user_id,
        "value": value
    });
    // User IDs and metadata stay out of these lines.
    let fields = json!({ "reason": reason.as_str(), "settingKey": setting });
    if let Err(error) = database.upsert("settings", "userId,key", &row).await {
        log::error("[DISABLE_REASON] Failed to track disable reason", fields);
        return Err(error);
    }
    record(database, user_id, setting, reason, metadata).await;
    log::info("[DISABLE_REASON] Tracked disable reason", fields);
    Ok(())
}

/// Best effort, because its failure does not undo the setting.
async fn record(
    database: &Database,
    user_id: &str,
    setting: &str,
    reason: Reason,
    metadata: Value,
) {
    let row = json!({
        "created_at": time::iso(Timestamp::now()),
        "metadata": metadata,
        "reason": reason.as_str(),
        "setting_key": setting,
        "user_id": user_id
    });
    if database.insert("disable_notifications", &row).await.is_err() {
        log::error(
            "[DISABLE_REASON] Failed to record disable notification",
            json!({ "reason": reason.as_str(), "settingKey": setting }),
        );
    }
}

async fn turn_on(
    database: &Database,
    user_id: &str,
    reason: Option<&str>,
    automatic: bool,
) -> Result<(), Error> {
    let now = time::iso(Timestamp::now());
    let user = format!("eq.{user_id}");
    let setting = format!("eq.{BOT}");
    let changes = json!({
        "auto_disabled_at": null,
        "auto_disabled_by": null,
        "disable_metadata": null,
        "disable_reason": null,
        "updated_at": now,
        "value": false
    });
    database.update("settings", &[("userId", &user), ("key", &setting)], &changes).await?;

    let reason = reason.map(|reason| format!("eq.{reason}"));
    let mut open = vec![
        ("user_id", user.as_str()),
        ("setting_key", setting.as_str()),
        ("resolved_at", "is.null"),
    ];
    open.extend(reason.as_deref().map(|reason| ("reason", reason)));
    let changes = json!({ "auto_resolved": automatic, "resolved_at": now });
    database.update("disable_notifications", &open, &changes).await.map(drop)
}
