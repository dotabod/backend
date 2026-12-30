//! `!test`, with which the bot's admins look into problems. Port of `test.ts`.

use std::env;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use dotabod_common::socket_client::RequestError;
use serde_json::{json, Value};

use super::answers::Ask;
use super::number::{parse_number, whole};
use crate::app::App;
use crate::channel::{Channel, View};

const STATS_PATH: &str = "IDOTA2MatchStats_570/GetRealtimeStats/v1/";
const TIMEOUT: Duration = Duration::from_secs(10);
const CARD_TIMEOUT: Duration = Duration::from_secs(5);

/// Whispers the result to the admin. Returns what to say in chat.
pub async fn run(
    app: &Arc<App>,
    channel: &Channel,
    view: &View,
    ask: &Ask<'_>,
    name: &str,
    admin_id: &str,
) -> Option<String> {
    let streamer = &view.streamer;
    let match_id = view.match_id();
    let typed = ask.args.get(1).map(String::as_str).unwrap_or_default();
    let mut said = None;
    let text = match ask.args.first().map_or("", String::as_str) {
        "subscription" => streamer.subscription.as_ref().map_or_else(String::new, |it| {
            json!({ "id": it.id, "tier": it.tier, "status": it.status, "isGift": it.is_gift })
                .to_string()
        }),
        "user" => format!(
            "      Channel: {name}\n      Account ID: {}\n      Steam32 ID: {}\n      Token: {}\n    ",
            streamer.twitch_id,
            streamer.steam_id.unwrap_or_default(),
            streamer.token,
        ),
        "game" => view.packet.as_ref().map_or_else(String::new, |packet| json!(**packet).to_string()),
        "2m" => {
            let filter = json!({ "match.match_id": match_id });
            match app.mongo.find_one("delayedGames", filter).await {
                Ok(game) => json!(game).to_string(),
                Err(_) => "Error fetching data".to_owned(),
            }
        }
        "reset" => {
            app.reset_match(channel).await;
            "Reset".to_owned()
        }
        "cards" => {
            said = Some(format!("cards! {}", match_id.unwrap_or("undefined")));
            cards(app, view).await.unwrap_or_else(|error| format!("Error getting cards: {error}"))
        }
        "card" => {
            let account = ask.args.get(1).and_then(|typed| parse_number(typed)).map(whole);
            match app.steam.request("getCard", [json!(account)], CARD_TIMEOUT).await {
                Ok(card) => {
                    said = Some("card!".to_owned());
                    card.to_string()
                }
                Err(error) => format!("Error getting card: {}", describe(&error)),
            }
        }
        "logs" => logs(app, name.trim_start_matches('#')).await,
        "server" => return server(app, view, name, typed, admin_id).await,
        _ => "Invalid command".to_owned(),
    };
    app.whisper(admin_id, &text);
    said
}

fn describe(error: &RequestError) -> String {
    match error {
        RequestError::TimedOut => "operation has timed out".to_owned(),
        RequestError::Refused(reason) => reason.clone(),
    }
}

async fn cards(app: &App, view: &View) -> Result<String, String> {
    let roster = app.roster(view).await.map_err(|error| error.to_string())?;
    let mut accounts: Vec<u32> = Vec::new();
    for account in roster.players.iter().filter_map(|player| player.account_id) {
        if !accounts.contains(&account) {
            accounts.push(account);
        }
    }
    if accounts.is_empty() {
        return Ok("[]".to_owned());
    }
    let answer = app.steam.request("getCards", [json!(accounts), json!(false)], TIMEOUT).await;
    answer.map(|cards| cards.to_string()).map_err(|error| describe(&error))
}

/// A search for everything the logs hold about a user.
async fn logs(app: &App, name: &str) -> String {
    let columns = "name,id,accounts(providerAccountId),steam_accounts(steam32Id)";
    let query = [("select", columns), ("name", &*format!("eq.{name}"))];
    let users = app.database.select("users", &query).await.unwrap_or_default();
    let Some(user) = users.first() else { return "Couldn't find user".to_owned() };
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let (name, id) = (text(&user["name"]), text(&user["id"]));
    let account = user["accounts"].get(0).unwrap_or(&user["accounts"]);
    let twitch_id = text(&account["providerAccountId"]);
    let steam: Vec<_> = user["steam_accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|account| format!("steam32Id:{} or", account["steam32Id"]))
        .collect();
    [
        format!("channel:{name} or"),
        format!("name:{name} or"),
        steam.join(" "),
        format!("token:{id} or"),
        format!("userId:{id} or"),
        format!("message:*{id}* or"),
        format!("user:{id} or"),
        format!("token:{twitch_id} or"),
        "message:Starting! or".to_owned(),
        format!("twitchId:{twitch_id} or"),
        format!("lookupToken:{twitch_id}"),
    ]
    .map(|line| format!("    {line}\n"))
    .concat()
        + "  "
}

/// The live stats of the match that a Steam account is in. Does nothing without a Steam key.
async fn server(app: &App, view: &View, name: &str, typed: &str, admin_id: &str) -> Option<String> {
    let key = env::var("STEAM_WEB_API").ok().filter(|key| !key.is_empty())?;
    let own = view.streamer.steam_id.unwrap_or_default();
    let account = if typed.is_empty() { json!(own) } else { json!(typed) };
    let result = async {
        let found = app.steam.request("getUserSteamServer", [account], TIMEOUT).await;
        let found = found.map_err(|error| describe(&error))?;
        let server = found.as_str().filter(|id| !id.is_empty()).ok_or("no server")?;
        app.whisper(admin_id, &format!("Getting game data for {server}"));
        let api = env::var("STEAM_API_URL").ok().filter(|url| !url.is_empty());
        let api = api.as_deref().unwrap_or("https://api.steampowered.com");
        let request = app
            .http
            .get(format!("{}/{STATS_PATH}", api.trim_end_matches('/')))
            .query(&[("key", key.as_str()), ("server_steam_id", server)])
            .timeout(TIMEOUT);
        // The address holds the key.
        let failed = |error: reqwest::Error| error.without_url().to_string();
        let response = request.send().await.map_err(failed)?;
        if !response.status().is_success() {
            return Err(format!("Request failed with status code {}", response.status().as_u16()));
        }
        response.json::<Value>().await.map_err(failed)
    };
    match result.await {
        Ok(game) => {
            app.whisper(admin_id, &game.to_string());
            let token = &view.streamer.token;
            app.whisper(admin_id, &format!("name: {name} steam32id: {own} token: {token}"));
        }
        Err(error) => {
            log::error("[STEAM] Error getting user steam server", json!({ "error": error }));
            app.whisper(admin_id, &format!("Error: {error}"));
        }
    }
    None
}
