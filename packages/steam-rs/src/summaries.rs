//! Names and countries of players. Port of `player-summaries.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dotabod_common::log;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::time::{timeout, Instant};

use crate::cards::account_id;
use crate::session::Steam;
use crate::ttl_cache::{TtlCache, CAPACITY};

const FIRST_STEAM_ID: u64 = 76_561_197_960_265_728;
const NAMES_WITHIN: Duration = Duration::from_secs(10);
const WEB_TIMEOUT: Duration = Duration::from_secs(10);
const LOG_EVERY: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Summary {
    account_id: u32,
    country_code: Option<String>,
    persona_name: Option<String>,
}

#[derive(Clone, Default)]
struct WebSummary {
    name: Option<String>,
    country: Option<String>,
}

struct Recent {
    summaries: TtlCache<Summary>,
    hits: usize,
    misses: usize,
    expired: usize,
    evicted: usize,
    logged_at: Instant,
}

pub struct Summaries {
    steam: Steam,
    http: reqwest::Client,
    api: String,
    key: Option<String>,
    recent: Mutex<Recent>,
}

pub fn steam_id(account: u32) -> u64 {
    FIRST_STEAM_ID + u64::from(account)
}

fn trimmed(text: Option<&str>) -> Option<String> {
    text.map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

impl Summaries {
    pub fn new(steam: Steam, http: reqwest::Client, api: String, key: Option<String>) -> Self {
        let recent = Recent {
            summaries: TtlCache::new(CAPACITY),
            hits: 0,
            misses: 0,
            expired: 0,
            evicted: 0,
            logged_at: Instant::now(),
        };
        let key = key.filter(|key| !key.is_empty());
        Self { steam, http, api, key, recent: Mutex::new(recent) }
    }

    /// Leaves out accounts that cannot exist, and repeated ones.
    pub async fn get(&self, accounts: &[Value]) -> Vec<Summary> {
        let mut seen = HashSet::new();
        let accounts: Vec<_> = accounts
            .iter()
            .filter_map(account_id)
            .filter(|account| seen.insert(*account))
            .collect();
        let (mut found, missing) = self.recent().split(&accounts);
        if !missing.is_empty() {
            let loaded = self.load(&missing).await;
            self.recent().add(&loaded);
            found.extend(loaded.into_iter().map(|summary| (summary.account_id, summary)));
        }
        self.recent().log_if_due();
        accounts.iter().filter_map(|account| found.remove(account)).collect()
    }

    fn recent(&self) -> MutexGuard<'_, Recent> {
        self.recent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The connection knows every name. Only the web API knows countries.
    async fn load(&self, accounts: &[u32]) -> Vec<Summary> {
        let steam_ids: Vec<_> = accounts.iter().map(|account| steam_id(*account)).collect();
        let names = timeout(NAMES_WITHIN, self.steam.names(steam_ids.clone()));
        let (names, mut web) = tokio::join!(names, self.load_from_web(&steam_ids));
        let names = names.ok().flatten().unwrap_or_default();
        let summary = |account: &u32| {
            let steam_id = steam_id(*account);
            let web = web.remove(&steam_id).unwrap_or_default();
            let name = names.get(&steam_id).and_then(|name| trimmed(name.as_deref()));
            Summary {
                account_id: *account,
                country_code: web.country,
                persona_name: name.or(web.name),
            }
        };
        accounts.iter().map(summary).collect()
    }

    async fn load_from_web(&self, steam_ids: &[u64]) -> HashMap<u64, WebSummary> {
        let Some(key) = &self.key else { return HashMap::new() };
        let ids: Vec<_> = steam_ids.iter().map(u64::to_string).collect();
        let request = self
            .http
            .get(format!("{}/ISteamUser/GetPlayerSummaries/v2/", self.api))
            .query(&[("key", key.as_str()), ("steamids", &ids.join(","))])
            .timeout(WEB_TIMEOUT);
        match request.send().await {
            Ok(response) if response.status().is_success() => {
                read_players(&response.json().await.unwrap_or_default())
            }
            _ => HashMap::new(),
        }
    }
}

fn read_players(body: &Value) -> HashMap<u64, WebSummary> {
    let players = body["response"]["players"].as_array().map(Vec::as_slice).unwrap_or_default();
    let player = |player: &Value| {
        let steam_id = player["steamid"].as_str()?.parse().ok()?;
        let name = trimmed(player["personaname"].as_str());
        let country = trimmed(player["loccountrycode"].as_str());
        let country = country.map(|country| country.to_uppercase());
        Some((steam_id, WebSummary { name, country }))
    };
    players.iter().filter_map(player).collect()
}

impl Recent {
    fn split(&mut self, accounts: &[u32]) -> (HashMap<u32, Summary>, Vec<u32>) {
        self.expired += self.summaries.remove_expired();
        let mut found = HashMap::new();
        let mut missing = Vec::new();
        for account in accounts {
            match self.summaries.get(*account) {
                Some(summary) => {
                    found.insert(*account, summary.clone());
                }
                None => missing.push(*account),
            }
        }
        self.hits += found.len();
        self.misses += missing.len();
        (found, missing)
    }

    fn add(&mut self, summaries: &[Summary]) {
        for summary in summaries {
            self.summaries.insert(summary.account_id, summary.clone());
        }
        self.evicted += self.summaries.enforce_capacity();
    }

    fn log_if_due(&mut self) {
        let window = self.logged_at.elapsed();
        if window < LOG_EVERY {
            return;
        }
        log::info(
            "[STEAM] Player summary cache stats",
            json!({
                "capacityEvictions": self.evicted,
                "expiredEvictions": self.expired,
                "hits": self.hits,
                "misses": self.misses,
                "cacheSize": self.summaries.len(),
                "maxEntries": CAPACITY,
                // Without the length of the window the numbers are not rates.
                "windowMs": window.as_millis() as u64,
            }),
        );
        (self.hits, self.misses, self.expired, self.evicted) = (0, 0, 0, 0);
        self.logged_at = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_only_the_broken_parts_of_a_web_answer() {
        let players = read_players(&json!({ "response": { "players": [
            { "loccountrycode": 7, "personaname": " Name ", "steamid": "76561197960265851" },
            { "loccountrycode": "se", "personaname": " ", "steamid": "76561197960266184" },
            { "loccountrycode": "se", "steamid": "x" },
            "nobody",
        ] } }));
        assert_eq!(players.len(), 2);
        assert_eq!(players[&steam_id(123)].name.as_deref(), Some("Name"));
        assert_eq!(players[&steam_id(123)].country, None);
        assert_eq!(players[&steam_id(456)].name, None);
        assert_eq!(players[&steam_id(456)].country.as_deref(), Some("SE"));
        assert!(read_players(&json!([])).is_empty());
    }
}
