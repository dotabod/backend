//! Decides what the stream overlay hides. Port of the rules in `setupOBSBlockers`.

use crate::packet::{get, get_str, is_arcade, is_spectator, Object};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Blocker {
    /// The `type` sent to the overlay. `None` is the main menu, where nothing is hidden.
    Type(Option<&'static str>),
    /// Not a state seen during a match, so the streamer has left it.
    LeftMatch,
}

pub fn blocker(packet: &Object, game_state: &str) -> Blocker {
    if is_spectator(packet) {
        return Blocker::Type(Some("spectator"));
    }
    if is_arcade(packet) {
        return Blocker::Type(Some("arcade"));
    }
    let state = game_state.strip_prefix("DOTA_GAMERULES_STATE_").unwrap_or_default();
    Blocker::Type(match state {
        "PLAYER_DRAFT" => Some("draft"),
        "HERO_SELECTION" => Some(hero_selection(packet)),
        "PRE_GAME" | "GAME_IN_PROGRESS" => Some("playing"),
        // By strategy time every hero is locked in and visible to all players.
        "WAIT_FOR_PLAYERS_TO_LOAD"
        | "TEAM_SHOWCASE"
        | "CUSTOM_GAME_SETUP"
        | "WAIT_FOR_MAP_TO_LOAD"
        | "STRATEGY_TIME" => Some("empty"),
        "INIT" | "POST_GAME" => None,
        _ => return Blocker::LeftMatch,
    })
}

fn hero_selection(packet: &Object) -> &'static str {
    let picked = get(packet, &["hero", "id"]).and_then(|id| id.as_f64()).is_some_and(|id| id > 0.0);
    match get_str(packet, &["hero", "name"]) {
        // The enemy cannot see the pick yet.
        Some("") if picked => "strategy",
        Some(name) if picked && name.starts_with("npc_") => "strategy-2",
        _ => "picks",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn check(packet: Value, state: &str) -> Blocker {
        let state = format!("DOTA_GAMERULES_STATE_{state}");
        blocker(packet.as_object().expect("an object"), &state)
    }

    #[test]
    fn hides_a_pick_until_the_enemy_can_see_it() {
        let hero = |id: i32, name: &str| json!({ "hero": { "id": id, "name": name } });
        assert_eq!(check(hero(-1, ""), "HERO_SELECTION"), Blocker::Type(Some("picks")));
        assert_eq!(check(hero(5, ""), "HERO_SELECTION"), Blocker::Type(Some("strategy")));
        let visible = hero(5, "npc_dota_hero_crystal_maiden");
        assert_eq!(check(visible.clone(), "HERO_SELECTION"), Blocker::Type(Some("strategy-2")));
        assert_eq!(check(visible, "STRATEGY_TIME"), Blocker::Type(Some("empty")));
    }

    #[test]
    fn follows_the_match() {
        assert_eq!(check(json!({}), "PLAYER_DRAFT"), Blocker::Type(Some("draft")));
        assert_eq!(check(json!({}), "GAME_IN_PROGRESS"), Blocker::Type(Some("playing")));
        assert_eq!(check(json!({}), "POST_GAME"), Blocker::Type(None));
        assert_eq!(check(json!({}), "DISCONNECT"), Blocker::LeftMatch);
        assert_eq!(blocker(&Object::new(), ""), Blocker::LeftMatch);
    }

    #[test]
    fn puts_spectating_and_custom_games_first() {
        let spectator = json!({ "player": { "team_name": "spectator" } });
        assert_eq!(check(spectator, "GAME_IN_PROGRESS"), Blocker::Type(Some("spectator")));
        let arcade = json!({ "map": { "customgamename": "hero_demo" } });
        assert_eq!(check(arcade, "GAME_IN_PROGRESS"), Blocker::Type(Some("arcade")));
    }
}
