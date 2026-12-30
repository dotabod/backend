//! Ranks of the players in a match. Port of `get-players.ts`, `calculate-avg.ts` and
//! `player-summaries.ts`.

use std::collections::HashMap;

use crate::app::App;
use crate::roster::Player;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    pub account_id: u32,
    pub rank_tier: u32,
    pub leaderboard_rank: u32,
    pub lifetime_games: u32,
}

#[derive(Clone, Debug)]
pub struct MatchPlayers {
    pub players: Vec<Player>,
    /// In the order of `players`, or empty if Steam did not answer.
    pub cards: Vec<Card>,
    pub average_mmr: Option<f64>,
    pub game_mode: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub name: Option<String>,
    pub country: Option<String>,
}

impl App {
    /// Uses the stored game if `players` is empty. `Err` holds the answer for the viewer.
    pub async fn match_players(
        &self,
        _locale: &str,
        _match_id: Option<&str>,
        _players: &[Player],
    ) -> Result<MatchPlayers, String> {
        todo!()
    }

    /// The average rank in a match, such as `5000 · Divine☆2`. `Err` holds the answer for the
    /// viewer.
    pub async fn average_rank(
        &self,
        _locale: &str,
        _match_id: Option<&str>,
        _players: &[Player],
    ) -> Result<String, String> {
        todo!()
    }

    /// Names and countries from Steam. Empty if it does not answer.
    pub async fn summaries(&self, _account_ids: &[u32]) -> HashMap<u32, Summary> {
        todo!()
    }

    /// How many other Dotabod users are in a match.
    pub async fn other_streamers(
        &self,
        _match_id: Option<&str>,
        _players: &[Player],
        _token: &str,
    ) -> usize {
        todo!()
    }
}
