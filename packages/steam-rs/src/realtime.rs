//! Loads who plays which hero in a running match from the Steam web API. Port of
//! `GetRealTimeStats` in `steam.ts` and of `has-steam-data.ts`.

use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use mongodb::bson::{Bson, DateTime, Document};
use reqwest::StatusCode;
use serde_json::{json, Value};
use socketioxide::SocketIo;
use tokio::time::sleep;

use crate::cards::Cards;
use crate::js;
use crate::store::Store;
use crate::ttl_cache::Lookups;

pub const ROOM: &str = "steam";

const ATTEMPTS: u32 = 36;
const NOT_FOUND: &str = "Match not found";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq)]
pub enum Environment {
    Production,
    /// Accepts lobbies with bots, which have no accounts.
    Development,
    Other,
}

#[derive(Clone)]
pub struct Request {
    match_id: String,
    server_id: String,
    token: String,
    refresh_cards: bool,
    /// Loads everything again and waits for the heroes.
    refresh_all: bool,
}

impl Request {
    pub fn read(data: &Value) -> Self {
        let text = |key: &str| data[key].as_str().unwrap_or_default().to_owned();
        Self {
            match_id: text("match_id"),
            server_id: text("steam_server_id"),
            token: text("token"),
            refresh_cards: data["refetchCards"] == true,
            refresh_all: data["forceRefetchAll"] == true,
        }
    }
}

#[derive(Debug, PartialEq)]
struct Known {
    accounts: bool,
    heroes: bool,
}

pub struct Realtime {
    pub cards: Arc<Cards>,
    pub store: Arc<Store>,
    pub sockets: SocketIo,
    pub http: reqwest::Client,
    pub api: String,
    pub key: Option<String>,
    pub environment: Environment,
    pub lookups: Lookups<String, Result<Arc<Document>, String>>,
}

enum Failure {
    /// Steam wants us to slow down.
    Limited,
    Failed,
}

impl Realtime {
    pub async fn get(self: &Arc<Self>, request: Request) -> Result<Arc<Document>, String> {
        let lookup = Arc::clone(self).look_up(request.clone());
        let answer = self.lookups.run(request.match_id, lookup).await;
        answer.unwrap_or_else(|| Err(NOT_FOUND.to_owned()))
    }

    async fn look_up(self: Arc<Self>, request: Request) -> Result<Arc<Document>, String> {
        if request.server_id.is_empty() {
            return Err(NOT_FOUND.to_owned());
        }
        if self.environment == Environment::Production && !request.refresh_all {
            if let Some(saved) = self.store.game(&request.match_id).await? {
                if known(&saved, self.environment) == (Known { accounts: true, heroes: true }) {
                    return Ok(Arc::new(saved));
                }
            }
        }
        let mut attempt = 1;
        let game = self.fetch(&request, request.refresh_all, &mut attempt).await?;
        let game = Arc::new(game);
        if known(&game, self.environment).heroes {
            self.save_with_heroes(&request, &game).await?;
        } else if !request.refresh_all {
            self.store.save_game(&request.match_id, &game).await?;
            if request.refresh_cards {
                self.cards.get_all(&account_ids(&game), true).await?;
            }
            tokio::spawn(self.wait_for_heroes(request, attempt));
        }
        Ok(game)
    }

    /// Goes on after the first answer, which only had the accounts.
    async fn wait_for_heroes(self: Arc<Self>, request: Request, mut attempt: u32) {
        if !next_attempt(&mut attempt).await {
            return;
        }
        let Ok(game) = self.fetch(&request, true, &mut attempt).await else { return };
        if known(&game, self.environment).heroes {
            if let Err(error) = self.save_with_heroes(&request, &game).await {
                log::error(
                    "[STEAM] Failed to save the heroes of a match",
                    json!({ "error": error }),
                );
            }
        }
    }

    async fn save_with_heroes(&self, request: &Request, game: &Document) -> Result<(), String> {
        if self.environment == Environment::Production {
            self.store.save_game(&request.match_id, game).await?;
        }
        if !request.refresh_all {
            let heroes = json!({ "matchId": request.match_id, "token": request.token });
            // Only fails for sockets that are closing.
            let _ = self.sockets.to(ROOM).emit("saveHeroesForMatchId", &heroes).await;
        }
        Ok(())
    }

    /// Asks until the accounts are known, and the heroes if needed. After the last attempt any
    /// answer will do.
    async fn fetch(
        &self,
        request: &Request,
        with_heroes: bool,
        attempt: &mut u32,
    ) -> Result<Document, String> {
        loop {
            let answer = self.fetch_once(request).await;
            match answer {
                Ok(mut game) => {
                    let known = known(&game, self.environment);
                    let is_complete = known.accounts && (known.heroes || !with_heroes);
                    if is_complete || !next_attempt(attempt).await {
                        complete(&mut game, request);
                        return Ok(game);
                    }
                    continue;
                }
                Err(Failure::Limited) => sleep(limited_delay(*attempt)).await,
                Err(Failure::Failed) => {}
            }
            if !next_attempt(attempt).await {
                return Err(NOT_FOUND.to_owned());
            }
        }
    }

    async fn fetch_once(&self, request: &Request) -> Result<Document, Failure> {
        let failed = |error: String| {
            log::error("[STEAM] Failed to fetch game data:", json!({ "error": error }));
            Failure::Failed
        };
        let key = self.key.as_ref().filter(|key| !key.is_empty());
        let key = key.ok_or_else(|| failed("STEAM_WEB_API not set".to_owned()))?;
        let address = format!("{}/IDOTA2MatchStats_570/GetRealtimeStats/v1/", self.api);
        let query = [("key", key), ("server_steam_id", &request.server_id)];
        let sent = self.http.get(address).query(&query).timeout(REQUEST_TIMEOUT).send().await;
        // The address holds the key.
        let response = sent.map_err(|error| failed(error.without_url().to_string()))?;
        match response.status() {
            status @ (StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS) => {
                let status = status.as_u16();
                let message =
                    format!("[STEAM] Rate limited with {status} response. Backing off...");
                log::warn(&message, json!({}));
                Err(Failure::Limited)
            }
            // Common before the match is known. The next request usually works.
            StatusCode::BAD_REQUEST => Err(Failure::Failed),
            status if !status.is_success() => {
                Err(failed(format!("HTTP error! Status: {}", status.as_u16())))
            }
            _ => match response.json().await.map(js::from_json) {
                Ok(Bson::Document(game)) => Ok(game),
                Ok(_) => Err(failed("The answer is not an object".to_owned())),
                Err(error) => Err(failed(error.without_url().to_string())),
            },
        }
    }
}

fn known(game: &Document, environment: Environment) -> Known {
    let teams = players(game);
    let complete = teams.len() == 2 && teams.iter().all(|team| team.len() == 5);
    let all = |key: &str| {
        complete && teams.iter().copied().flatten().all(|player| js::is_truthy(field(player, key)))
    };
    let is_test_lobby = complete && environment == Environment::Development;
    Known { accounts: is_test_lobby || all("accountid"), heroes: all("heroid") }
}

fn field<'a>(value: &'a Bson, key: &str) -> Option<&'a Bson> {
    value.as_document()?.get(key)
}

/// The players of each team. Empty if a team has no list of players.
fn players(game: &Document) -> Vec<&[Bson]> {
    let teams = game.get_array("teams").map(Vec::as_slice).unwrap_or_default();
    let players = |team| Some(field(team, "players")?.as_array()?.as_slice());
    teams.iter().map(players).collect::<Option<_>>().unwrap_or_default()
}

fn account_ids(game: &Document) -> Vec<Value> {
    let ids = players(game).into_iter().flatten().map(|player| match field(player, "accountid") {
        Some(Bson::String(id)) => id.parse::<u32>().map_or(Value::Null, Value::from),
        id => id.and_then(js::as_number).map_or(Value::Null, |id| Value::from(id as u64)),
    });
    ids.collect()
}

fn complete(game: &mut Document, request: &Request) {
    let mut details = game.get_document("match").cloned().unwrap_or_default();
    // Steam sends a zero for as long as the match is delayed.
    details.insert("match_id", &request.match_id);
    details.insert("server_steam_id", &request.server_id);
    game.insert("match", details);
    if players(game).len() == 2 {
        for team in game.get_array_mut("teams").into_iter().flatten() {
            let players =
                team.as_document_mut().and_then(|team| team.get_array_mut("players").ok());
            if let Some(players) = players {
                let slot = |player: &Bson| field(player, "team_slot").and_then(js::as_number);
                players.sort_by(|one, other| {
                    slot(one).unwrap_or(0.0).total_cmp(&slot(other).unwrap_or(0.0))
                });
            }
        }
    }
    game.insert("createdAt", DateTime::now());
}

/// Waits before the next attempt. `false` if there is none left.
async fn next_attempt(attempt: &mut u32) -> bool {
    if *attempt >= ATTEMPTS {
        return false;
    }
    sleep(retry_delay(*attempt)).await;
    *attempt += 1;
    true
}

pub fn retry_delay(attempt: u32) -> Duration {
    let millis = (5000.0 * 1.1_f64.powf(f64::from(attempt - 1))).round();
    Duration::from_millis(millis.min(10_000.0) as u64)
}

fn limited_delay(attempt: u32) -> Duration {
    Duration::from_secs((5 << (attempt - 1).min(3)).min(30))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::doc;

    fn seconds(delay: impl Fn(u32) -> Duration, attempts: [u32; 5]) -> [f64; 5] {
        attempts.map(|attempt| delay(attempt).as_secs_f64())
    }

    #[test]
    fn waits_as_long_as_the_node_service() {
        assert_eq!(seconds(retry_delay, [1, 2, 3, 8, 35]), [5.0, 5.5, 6.05, 9.744, 10.0]);
        assert_eq!(seconds(limited_delay, [1, 2, 3, 4, 35]), [5.0, 10.0, 20.0, 30.0, 30.0]);
    }

    #[test]
    fn needs_two_full_teams_with_accounts_and_heroes() {
        let team = |players: usize, account: &str, hero: i32| {
            doc! { "players": vec![doc! { "accountid": account, "heroid": hero }; players] }
        };
        let check = |second: Document, environment| {
            let known = known(&doc! { "teams": [team(5, "123", 1), second] }, environment);
            (known.accounts, known.heroes)
        };
        let (production, development) = (Environment::Production, Environment::Development);
        assert_eq!(check(team(5, "123", 1), production), (true, true));
        assert_eq!(check(team(5, "123", 0), production), (true, false));
        assert_eq!(check(team(5, "", 1), production), (false, true));
        assert_eq!(check(team(5, "", 1), development), (true, true));
        for environment in [production, development] {
            assert_eq!(check(team(3, "123", 1), environment), (false, false));
            assert_eq!(check(doc! {}, environment), (false, false));
        }
        let nothing = Known { accounts: false, heroes: false };
        assert_eq!(known(&Document::new(), production), nothing);
    }

    #[test]
    fn completes_the_match_and_sorts_the_players() {
        let team = doc! { "players": [{ "team_slot": 2 }, { "team_slot": 0 }, { "team_slot": 1 }] };
        let mut game =
            doc! { "match": { "match_id": "0", "game_mode": 22 }, "teams": [&team, &team] };
        let request =
            Request::read(&json!({ "match_id": "7", "steam_server_id": "9", "token": "t" }));
        complete(&mut game, &request);
        let expected = doc! { "match_id": "7", "game_mode": 22, "server_steam_id": "9" };
        assert_eq!(game.get_document("match").unwrap(), &expected);
        let slots: Vec<_> =
            players(&game).concat().iter().map(|one| field(one, "team_slot").cloned()).collect();
        assert_eq!(slots, [0, 1, 2, 0, 1, 2].map(|slot| Some(Bson::Int32(slot))));
        assert!(game.get_datetime("createdAt").is_ok());
    }
}
