//! Records why the bot or one of its features was turned off, for the dashboard. Port of
//! `disableReason`.

use serde_json::Value;

use crate::database::{Database, Error};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reason {
    AccountSharing,
    ApiError,
    BotBanned,
    ChatPermissionDenied,
    ManualDisable,
    TokenRevoked,
}

/// Turns the bot off for a user. The error is already logged, so callers may ignore it.
pub async fn disable(
    _database: &Database,
    _user_id: &str,
    _reason: Reason,
    _metadata: Value,
) -> Result<(), Error> {
    todo!()
}

/// Turns the bot on again. With a reason, only notifications about that reason are resolved.
/// `automatic` tells that the user did not ask for it.
pub async fn enable(
    _database: &Database,
    _user_id: &str,
    _reason: Option<Reason>,
    _automatic: bool,
) {
    todo!()
}

/// Turns off any other setting, such as `bets`. The error is already logged.
pub async fn disable_setting(
    _database: &Database,
    _user_id: &str,
    _setting: &str,
    _reason: Reason,
    _metadata: Value,
) -> Result<(), Error> {
    todo!()
}

/// Tells the user about a problem with the bot without turning it off.
pub async fn notify(_database: &Database, _user_id: &str, _reason: Reason, _metadata: Value) {
    todo!()
}
