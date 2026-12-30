//! Loads a streamer from the database. Port of `get-db-user.ts`.

use dotabod_common::database::{Database, Error};
use dotabod_common::time;
use serde_json::Value;

use crate::settings::{Settings, Subscription};
use crate::streamer::{SteamAccount, Streamer};

const COLUMNS: &str = "id,name,mmr,steam32Id,stream_online,stream_start_date,beta_tester,locale,\
    banned_at,\
    subscriptions(id,tier,status,isGift),\
    Account:accounts(providerAccountId,requires_refresh,scope),\
    SteamAccount:steam_accounts(mmr,steam32Id,leaderboard_rank,name),\
    settings(key,value)";

#[derive(Clone, Copy)]
pub enum Who<'a> {
    Token(&'a str),
    TwitchId(&'a str),
}

#[derive(Debug)]
pub struct Loaded {
    pub streamer: Streamer,
    pub online: bool,
}

/// `None` is a confirmed answer: there is no such user, or they are banned or have to sign in
/// again. An error says nothing about the user.
pub async fn load(database: &Database, who: Who<'_>) -> Result<Option<Loaded>, Error> {
    let token = match who {
        Who::Token(token) => token.to_owned(),
        Who::TwitchId(id) => {
            let account = format!("eq.{id}");
            let query =
                [("select", "userId"), ("provider", "eq.twitch"), ("providerAccountId", &account)];
            let accounts = database.select("accounts", &query).await?;
            match accounts.first().and_then(|account| account["userId"].as_str()) {
                Some(token) => token.to_owned(),
                None => return Ok(None),
            }
        }
    };
    if token.is_empty() {
        return Ok(None);
    }
    let query = [("select", COLUMNS), ("id", &format!("eq.{token}"))];
    Ok(database.select("users", &query).await?.first().and_then(read_user))
}

fn read_user(user: &Value) -> Option<Loaded> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    // The relation comes back as an object or as a list, depending on the constraint.
    let account = user["Account"].get(0).unwrap_or(&user["Account"]);
    let banned = user["banned_at"].as_str().is_some_and(|at| !at.is_empty());
    if banned || !account.is_object() || account["requires_refresh"] == true {
        return None;
    }
    let accounts: Vec<_> = list(&user["SteamAccount"])
        .filter_map(|account| {
            Some(SteamAccount {
                steam_id: steam_id(&account["steam32Id"])?,
                mmr: account["mmr"].as_f64().unwrap_or_default(),
                leaderboard_rank: account["leaderboard_rank"]
                    .as_u64()
                    .and_then(|rank| rank.try_into().ok()),
                has_name: account["name"].as_str().is_some_and(|name| !name.is_empty()),
            })
        })
        .collect();
    let subscriptions: Vec<_> = list(&user["subscriptions"])
        .map(|subscription| Subscription {
            id: text(&subscription["id"]),
            is_gift: subscription["isGift"] == true,
            status: text(&subscription["status"]),
            tier: text(&subscription["tier"]),
        })
        .collect();
    let active = subscriptions.iter().find(|subscription| subscription.is_active());
    let mmr = user["mmr"].as_f64().filter(|mmr| *mmr != 0.0);
    let settings = list(&user["settings"])
        .filter_map(|row| Some((row["key"].as_str()?.to_owned(), row["value"].clone())));
    Some(Loaded {
        online: user["stream_online"] == true,
        streamer: Streamer {
            token: text(&user["id"]),
            twitch_id: text(&account["providerAccountId"]),
            name: text(&user["name"]),
            locale: text(&user["locale"]),
            can_chat: may_chat(&account["scope"]),
            beta_tester: user["beta_tester"] == true,
            stream_started: user["stream_start_date"].as_str().and_then(time::parse),
            // Set on the user only until their first Steam account is linked.
            mmr: mmr.or_else(|| Some(accounts.first()?.mmr)).unwrap_or_default(),
            steam_id: steam_id(&user["steam32Id"]).or_else(|| Some(accounts.first()?.steam_id)),
            settings: Settings::new(settings),
            subscription: active.or(subscriptions.first()).cloned(),
            accounts,
        },
    })
}

/// Whether the scopes a streamer granted let the bot write in their channel.
pub fn may_chat(scope: &Value) -> bool {
    scope.as_str().is_some_and(|scope| scope.contains("channel:bot"))
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn steam_id(value: &Value) -> Option<u32> {
    value.as_u64()?.try_into().ok().filter(|id| *id != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user() -> Value {
        json!({
            "Account": { "providerAccountId": "77", "requires_refresh": false, "scope": "a channel:bot" },
            "SteamAccount": [
                { "leaderboard_rank": null, "mmr": 4000, "steam32Id": 11 },
                { "leaderboard_rank": 90, "mmr": 9000, "steam32Id": 12 }
            ],
            "banned_at": null,
            "id": "token",
            "locale": "en",
            "mmr": 0,
            "name": "Streamer",
            "settings": [{ "key": "chatter", "value": false }],
            "steam32Id": null,
            "stream_online": true,
            "subscriptions": [
                { "id": "old", "isGift": false, "status": "CANCELED", "tier": "PRO" },
                { "id": "new", "isGift": false, "status": "ACTIVE", "tier": "PRO" }
            ]
        })
    }

    #[test]
    fn reads_a_streamer() {
        let Loaded { online, streamer } = read_user(&user()).unwrap();
        assert!(online);
        assert_eq!((streamer.token.as_str(), streamer.twitch_id.as_str()), ("token", "77"));
        assert_eq!((streamer.mmr, streamer.steam_id), (4000.0, Some(11)));
        let ranks: Vec<_> = streamer.accounts.iter().map(|a| a.leaderboard_rank).collect();
        assert_eq!(ranks, [None, Some(90)]);
        assert_eq!(streamer.subscription.as_ref().unwrap().id, "new");
        assert!(streamer.can_chat && !streamer.is_on("chatter"));
    }

    #[test]
    fn prefers_values_set_on_the_user() {
        let mut user = user();
        user["mmr"] = json!(5000);
        user["steam32Id"] = json!(12);
        let streamer = read_user(&user).unwrap().streamer;
        assert_eq!((streamer.mmr, streamer.steam_id), (5000.0, Some(12)));
    }

    #[test]
    fn rejects_users_who_cannot_use_the_bot() {
        for (key, value) in [
            ("banned_at", json!("2026-01-01T00:00:00Z")),
            ("Account", Value::Null),
            ("Account", json!([])),
            ("Account", json!([{ "providerAccountId": "77", "requires_refresh": true }])),
        ] {
            let mut user = user();
            user[key] = value;
            assert!(read_user(&user).is_none(), "{key}");
        }
    }
}
