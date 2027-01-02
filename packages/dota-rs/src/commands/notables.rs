//! Lets moderators name players for `!np`. Port of the first half of `np.ts`.

use std::future::Future;

use dotabod_common::mongo::{self, Mongo};
use serde_json::{json, Value};

use super::answers::Ask;
use super::number::{parse_number, whole};
use super::song::Moderator;

/// The names that channels gave to players.
pub trait Notables: Sync {
    type Error;

    /// Stores a player, or replaces the one with the same account and channel.
    fn save(&self, player: Value) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Returns whether there was such a player.
    fn remove(&self, player: Value) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

impl Notables for Mongo {
    type Error = mongo::Error;

    async fn save(&self, player: Value) -> Result<(), mongo::Error> {
        let key = json!({ "account_id": player["account_id"], "channel": player["channel"] });
        self.upsert("notablePlayers", key, player).await
    }

    async fn remove(&self, player: Value) -> Result<bool, mongo::Error> {
        self.delete_one("notablePlayers", player).await
    }
}

/// The answer to `!np add` and `!np remove`. `None` for anything else.
pub async fn edit<N: Notables>(
    ask: &Ask<'_>,
    channel_id: &str,
    user: &str,
    notables: &N,
    moderator: &impl Moderator,
) -> Result<Option<String>, N::Error> {
    let (action, rest) = match ask.args {
        [action, rest @ ..] if action == "add" || action == "remove" => (action, rest),
        _ => return Ok(None),
    };
    let typed = rest.first().map(String::as_str).unwrap_or_default();
    let account = parse_number(typed).filter(|account| *account != 0.0).map(whole);
    if action == "remove" {
        let Some(account) = account else { return Ok(Some(ask.t("npRemove", json!({})))) };
        let player = json!({ "account_id": account, "channel": channel_id });
        let key = if notables.remove(player).await? { "npRemoved" } else { "npUnknown" };
        return Ok(Some(ask.t(key, json!({ "steamid": typed }))));
    }
    let name = rest.get(1..).unwrap_or_default().join(" ");
    let Some(account) = account.filter(|_| !name.is_empty()) else {
        return Ok(Some(ask.t("npAdd", json!({}))));
    };
    let name = moderator.moderate(&name).await.unwrap_or_else(|| "Player".to_owned());
    let player = json!({
        "account_id": account, "addedBy": user, "channel": channel_id, "name": name,
    });
    notables.save(player).await?;
    Ok(Some(ask.t("npAdded", json!({ "name": name }))))
}
