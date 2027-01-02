//! Ranks of the players in a match. Port of `get-players.ts`, `calculate-avg.ts` and
//! `player-summaries.ts`.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::app::App;
use crate::commands::lobby::Profiles;
use crate::ranks::{mmr_to_tier, tier_to_mmr, title};
use crate::roster::{Lookup, Player, Roster};

/// An Immortal, whatever the place on the leaderboard.
const IMMORTAL: i32 = 80;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    pub account_id: u32,
    /// Negative for a player without an account.
    pub rank_tier: i32,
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

impl Card {
    fn read(card: &Value) -> Self {
        let number = |key: &str| card[key].as_f64().unwrap_or_default().max(0.0) as u32;
        Self {
            account_id: number("account_id"),
            rank_tier: card["rank_tier"].as_f64().unwrap_or_default() as i32,
            leaderboard_rank: number("leaderboard_rank"),
            lifetime_games: number("lifetime_games"),
        }
    }
}

impl MatchPlayers {
    /// Such as `5000 · Divine☆2`, or `#120` for a match of players on the leaderboard.
    pub(crate) fn average(&self) -> String {
        let mmr = average(self.cards.iter().map(|card| tier_to_mmr(card.rank_tier.max(0) as u32)));
        let place = average(self.cards.iter().map(|card| card.leaderboard_rank.into()));
        let known = self.average_mmr.filter(|mmr| *mmr != 0.0);
        let suffix = known.map(|mmr| format!(" · {mmr} MMR")).unwrap_or_default();
        match mmr_to_tier(mmr) {
            _ if place > 0.0 => format!("#{place}{suffix}"),
            0 | 80 => format!("Immortal{suffix}"),
            tier => format!("{mmr} · {}{suffix}", title(tier)),
        }
    }
}

/// Leaves out zeros, which stand for unknown.
fn average(numbers: impl Iterator<Item = f64>) -> f64 {
    let known: Vec<_> = numbers.filter(|number| *number != 0.0).collect();
    let sum: f64 = known.iter().sum();
    (sum / known.len().max(1) as f64 + 0.5).floor()
}

impl App {
    /// Uses the stored game if `players` is empty. `Err` holds the answer for the viewer.
    pub async fn match_players(
        &self,
        locale: &str,
        match_id: Option<&str>,
        players: &[Player],
    ) -> Result<MatchPlayers, String> {
        let i18n = self.translations();
        let answer = |key: &str| i18n.t(locale, key, &json!({ "emote": "PauseChamp" }));
        let match_id = match_id.filter(|id| !id.is_empty()).ok_or_else(|| answer("notPlaying"))?;
        if match_id.parse::<f64>().is_ok_and(|id| id != 0.0) {
            let game = self.game(match_id).await.map_err(|_| answer("gameNotFound"))?;
            if game.is_none() && players.is_empty() {
                return Err(answer("missingMatchData"));
            }
            let game = game.unwrap_or_default();
            let players =
                if players.is_empty() { Roster::of_game(&game).players } else { players.to_vec() };
            return Ok(MatchPlayers {
                cards: self.cards_of(&players).await,
                average_mmr: game["average_mmr"].as_f64(),
                game_mode: game["match"]["game_mode"].as_i64(),
                players,
            });
        }
        Err(answer("gameNotFound"))
    }

    /// Vision reads the places on the leaderboard from the screen. Otherwise Steam knows them.
    async fn cards_of(&self, players: &[Player]) -> Vec<Card> {
        let place = |player: &Player| player.rank.unwrap_or_default().max(0.0) as u32;
        let accounts: Vec<u32> =
            players.iter().map(|player| player.account_id.unwrap_or_default()).collect();
        if players.iter().any(|player| place(player) != 0) {
            let card = |(player, account_id): (&Player, &u32)| Card {
                account_id: *account_id,
                rank_tier: IMMORTAL,
                leaderboard_rank: place(player),
                lifetime_games: 0,
            };
            return players.iter().zip(&accounts).map(card).collect();
        }
        // Players without an account get a card as well, which keeps the order.
        self.steam.cards(&accounts).await.iter().map(Card::read).collect()
    }

    /// The average rank in a match, such as `5000 · Divine☆2`. `Err` holds the answer for the
    /// viewer.
    pub async fn average_rank(
        &self,
        locale: &str,
        match_id: Option<&str>,
        players: &[Player],
    ) -> Result<String, String> {
        Ok(self.match_players(locale, match_id, players).await?.average())
    }

    /// Names and countries from Steam. Empty if it does not answer.
    pub async fn summaries(&self, account_ids: &[u32]) -> HashMap<u32, Summary> {
        let mut accounts: Vec<u32> = account_ids.iter().copied().filter(|id| *id != 0).collect();
        accounts.sort_unstable();
        accounts.dedup();
        if accounts.is_empty() {
            return HashMap::new();
        }
        let text =
            |value: &Value| value.as_str().filter(|text| !text.is_empty()).map(str::to_owned);
        let answer = self.steam.summaries(&accounts).await;
        let read = |summary: &Value| {
            let account = u32::try_from(summary["account_id"].as_u64()?).ok()?;
            let name = text(&summary["persona_name"]);
            Some((account, Summary { name, country: text(&summary["country_code"]) }))
        };
        answer.iter().filter_map(read).collect()
    }

    /// How many other Dotabod users are in a match.
    pub async fn other_streamers(
        &self,
        match_id: Option<&str>,
        players: &[Player],
        token: &str,
    ) -> usize {
        let mut rows = Vec::new();
        if let Some(match_id) = match_id.filter(|id| !matches!(*id, "" | "0")) {
            let id = format!("eq.{match_id}");
            let query = [("select", "userId"), ("matchId", id.as_str())];
            rows.extend(self.database.select("matches", &query).await.unwrap_or_default());
        }
        let accounts: Vec<_> = players
            .iter()
            .filter_map(|player| player.account_id)
            .map(|account| account.to_string())
            .collect();
        if !accounts.is_empty() {
            let accounts = format!("in.({})", accounts.join(","));
            let query = [("select", "userId"), ("steam32Id", accounts.as_str())];
            rows.extend(self.database.select("steam_accounts", &query).await.unwrap_or_default());
        }
        let users: HashSet<_> = rows
            .iter()
            .filter_map(|row| row["userId"].as_str())
            .filter(|user| !user.is_empty() && *user != token)
            .collect();
        users.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn average_of(cards: &[(i32, u32)], average_mmr: Option<f64>) -> String {
        let card = |(rank_tier, leaderboard_rank): &(i32, u32)| Card {
            account_id: 1,
            rank_tier: *rank_tier,
            leaderboard_rank: *leaderboard_rank,
            lifetime_games: 0,
        };
        let cards = cards.iter().map(card).collect();
        MatchPlayers { players: Vec::new(), cards, average_mmr, game_mode: None }.average()
    }

    #[test]
    fn averages_only_known_ranks() {
        assert_eq!(average_of(&[(53, 0), (55, 0), (0, 0), (-10, 0)], None), "3619 · Legend☆4");
        assert_eq!(average_of(&[(80, 100), (80, 201), (80, 0)], Some(9000.0)), "#151 · 9000 MMR");
        assert_eq!(average_of(&[(80, 0)], None), "Immortal");
        assert_eq!(average_of(&[], None), "Immortal");
    }
}
