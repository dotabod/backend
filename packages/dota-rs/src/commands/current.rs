//! What the live packet says about the current match. Port of `get-current-match-id.ts`.

use crate::packet::{get_str, is_arcade, is_playing_match, is_spectator, Object};

const ACTIVE_STATES: [&str; 6] = [
    "DOTA_GAMERULES_STATE_PLAYER_DRAFT",
    "DOTA_GAMERULES_STATE_WAIT_FOR_PLAYERS_TO_LOAD",
    "DOTA_GAMERULES_STATE_HERO_SELECTION",
    "DOTA_GAMERULES_STATE_STRATEGY_TIME",
    "DOTA_GAMERULES_STATE_PRE_GAME",
    "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS",
];

#[derive(Clone, Copy)]
pub struct Current<'a> {
    pub packet: Option<&'a Object>,
    /// Whether the packet is recent enough to answer questions about the match.
    pub fresh: bool,
    pub is_dev: bool,
}

impl<'a> Current<'a> {
    /// The match ID in the packet, however old it is.
    pub fn match_id(&self) -> Option<&'a str> {
        get_str(self.packet?, &["map", "matchid"]).filter(|id| !id.is_empty())
    }

    /// The match whose players can be looked up.
    pub fn roster_match_id(&self) -> Option<&'a str> {
        let packet = self.active()?;
        let watched = is_playing_match(packet, true, self.is_dev) || is_spectator(packet);
        self.match_id().filter(|id| watched && is_public(id))
    }

    /// Whether the hero in the packet can be described. That includes custom games.
    pub fn has_hero(&self) -> bool {
        self.active().is_some_and(|packet| {
            is_playing_match(packet, true, self.is_dev) || is_spectator(packet) || is_arcade(packet)
        })
    }

    pub fn is_custom_game(&self) -> bool {
        self.active().is_some_and(is_arcade)
    }

    fn active(&self) -> Option<&'a Object> {
        let packet = self.packet.filter(|_| self.fresh)?;
        let state = get_str(packet, &["map", "game_state"])?;
        let winner = get_str(packet, &["map", "win_team"]).unwrap_or_default();
        (ACTIVE_STATES.contains(&state) && matches!(winner, "" | "none")).then_some(packet)
    }
}

/// Custom games and menus have match ID 0.
pub fn is_public(match_id: &str) -> bool {
    super::number::parse_number(match_id).is_some_and(|id| id != 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn check(packet: Value, fresh: bool) -> (Option<String>, bool, bool) {
        let packet = packet.as_object();
        let current = Current { packet, fresh, is_dev: false };
        let id = current.roster_match_id().map(str::to_owned);
        (id, current.has_hero(), current.is_custom_game())
    }

    fn playing(id: &str, state: &str, winner: &str) -> Value {
        json!({
            "map": { "game_state": state, "matchid": id, "win_team": winner },
            "player": { "activity": "playing" }
        })
    }

    #[test]
    fn needs_a_fresh_packet_from_a_running_match() {
        let running = playing("77", "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS", "none");
        assert_eq!(check(running.clone(), true), (Some("77".to_owned()), true, false));
        assert_eq!(check(running, false), (None, false, false));
        let ended = playing("77", "DOTA_GAMERULES_STATE_POST_GAME", "radiant");
        assert_eq!(check(ended, true), (None, false, false));
        let won = playing("77", "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS", "dire");
        assert_eq!(check(won, true), (None, false, false));
        let no_id = playing("0", "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS", "none");
        assert_eq!(check(no_id, true), (None, true, false));
    }

    #[test]
    fn allows_heroes_but_not_rosters_in_custom_games() {
        let mut demo = playing("0", "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS", "none");
        demo["map"]["customgamename"] = json!("hero_demo");
        assert_eq!(check(demo, true), (None, true, true));
    }

    #[test]
    fn allows_spectators() {
        let mut watching = playing("89", "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS", "none");
        watching["player"] = json!({ "activity": "watching", "team_name": "spectator" });
        assert_eq!(check(watching, true), (Some("89".to_owned()), true, false));
    }
}
