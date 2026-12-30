//! Saves the public matches that the Game Coordinator lists every 30 seconds. Port of
//! `source-tv-games.ts` and `source-tv-collector.ts`.

use std::collections::HashSet;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use mongodb::bson::DateTime;
use prost::Message;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{interval, sleep, MissedTickBehavior};

use crate::proto::{SourceTvGame, SourceTvGames};
use crate::session::{Link, Steam};
use crate::store::Store;

const POLL_EVERY: Duration = Duration::from_secs(30);
const POLL_TIMEOUT: Duration = Duration::from_secs(30);
const PAGE_EVERY: Duration = Duration::from_millis(500);
const PAGE_SIZE: u32 = 10;
const LAST_PAGE: u32 = 90;

#[derive(Debug, PartialEq)]
pub struct Game {
    pub match_id: String,
    pub server_steam_id: String,
    pub average_mmr: Option<u32>,
    pub game_mode: Option<u32>,
    pub lobby_type: Option<u32>,
    pub spectators: Option<u32>,
    /// The account and the hero.
    pub players: Vec<(Option<u32>, Option<u32>)>,
}

/// Leaves out matches that several pages list.
#[derive(Default)]
struct Collector {
    lobbies: HashSet<u64>,
    matches: HashSet<u64>,
    games: Vec<Game>,
}

impl Collector {
    /// `None` if a match has no ID.
    fn add(&mut self, games: Vec<SourceTvGame>) -> Option<()> {
        for game in games {
            let lobby = game.lobby_id?;
            if game.players.is_empty() || !self.lobbies.insert(lobby) {
                continue;
            }
            let match_id = game.match_id?;
            if !self.matches.insert(match_id) {
                continue;
            }
            self.games.push(Game {
                match_id: decimal(match_id),
                server_steam_id: decimal(game.server_steam_id?),
                average_mmr: game.average_mmr,
                game_mode: game.game_mode,
                lobby_type: game.lobby_type,
                spectators: game.spectators,
                players: game.players.iter().map(|one| (one.account_id, one.hero_id)).collect(),
            });
        }
        Some(())
    }
}

/// The Node service reads IDs as signed numbers.
fn decimal(id: u64) -> String {
    (id as i64).to_string()
}

pub async fn run(steam: Steam, store: Arc<Store>) {
    let mut link = steam.watch();
    if link.wait_for(|link| *link == Link::Ready).await.is_err() {
        return;
    }
    let mut polls = interval(POLL_EVERY);
    polls.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        // Every new session with the Game Coordinator starts with a poll.
        tokio::select! {
            _ = polls.tick() => {}
            changed = link.changed() => if changed.is_err() { return },
        }
        if *link.borrow() != Link::Ready {
            link.mark_unchanged();
            continue;
        }
        let started = DateTime::now();
        match poll(&steam).await {
            Ok(games) if games.is_empty() => {}
            Ok(games) => {
                if let Err(error) = store.save_source_tv(started, &games).await {
                    log::error("Error saving games:", json!({ "error": error }));
                }
            }
            Err(error) => log::error("Error fetching games:", json!({ "error": error })),
        }
        link.mark_unchanged();
    }
}

/// Returns nothing if a page is missing. The next poll starts over.
async fn poll(steam: &Steam) -> Result<Vec<Game>, &'static str> {
    let mut pages = steam.source_tv_pages();
    let mut requests = interval(PAGE_EVERY);
    let mut timeout = pin!(sleep(POLL_TIMEOUT));
    let mut collector = Collector::default();
    let mut start = 0;
    loop {
        tokio::select! {
            _ = requests.tick(), if start <= LAST_PAGE => {
                steam.request_source_tv_page(start);
                start += PAGE_SIZE;
            }
            page = pages.recv() => {
                let page = match page {
                    Ok(page) => SourceTvGames::decode(page).unwrap_or_default(),
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return Ok(Vec::new()),
                };
                let Some(page_start) = page.start_game else { continue };
                collector.add(page.games).ok_or("A match has no ID")?;
                if page.league_id == Some(0) && page_start == LAST_PAGE {
                    return Ok(collector.games);
                }
            }
            () = &mut timeout => return Ok(Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::SourceTvPlayer;

    const SERVER: u64 = 90_071_996_842_377_217;

    fn game(lobby: u64, match_id: u64) -> SourceTvGame {
        SourceTvGame {
            server_steam_id: Some(SERVER),
            lobby_id: Some(lobby),
            match_id: Some(match_id),
            average_mmr: Some(9000),
            players: vec![SourceTvPlayer { account_id: Some(17), hero_id: Some(44) }],
            ..SourceTvGame::default()
        }
    }

    #[test]
    fn keeps_the_first_lobby_and_the_first_match() {
        // Far above 32 bits, where a shortened ID would look the same.
        let id = |low: u64| (2 << 32) + low;
        let empty = SourceTvGame { players: vec![], ..game(id(1), id(1)) };
        let mut collector = Collector::default();
        collector.add(vec![empty, game(id(1), id(2))]).unwrap();
        let next =
            [(1, 3), (2, 2), (2, 4), (3, 5)].map(|(lobby, game_id)| game(id(lobby), id(game_id)));
        collector.add(next.into()).unwrap();

        let found: Vec<_> = collector.games.iter().map(|game| game.match_id.as_str()).collect();
        assert_eq!(found, ["8589934594", "8589934597"]);
        assert_eq!(collector.games[0].server_steam_id, SERVER.to_string());
        assert_eq!(collector.games[0].players, [(Some(17), Some(44))]);
    }

    #[test]
    fn writes_ids_with_every_bit() {
        let ids = [u64::from(u32::MAX), (1 << 53) + 1, i64::MAX as u64, 1 << 63, u64::MAX];
        let expected =
            ["4294967295", "9007199254740993", "9223372036854775807", "-9223372036854775808", "-1"];
        assert_eq!(ids.map(decimal), expected);
    }

    #[test]
    fn rejects_a_match_without_an_id() {
        for broken in [
            SourceTvGame { lobby_id: None, ..game(1, 1) },
            SourceTvGame { match_id: None, ..game(1, 1) },
            SourceTvGame { server_steam_id: None, ..game(1, 1) },
        ] {
            assert!(Collector::default().add(vec![broken]).is_none());
        }
    }
}
