//! Read-only questions about one GSI packet.

pub use dotabod_common::Object;
use serde_json::Value;

/// Follows `path` through nested objects. A missing key and a non-object parent are both `None`.
pub fn get<'a>(packet: &'a Object, path: &[&str]) -> Option<&'a Value> {
    let (last, parents) = path.split_last()?;
    let mut object = packet;
    for key in parents {
        object = object.get(*key)?.as_object()?;
    }
    object.get(*last)
}

pub fn get_str<'a>(packet: &'a Object, path: &[&str]) -> Option<&'a str> {
    get(packet, path)?.as_str()
}

/// Writes a number like JavaScript does. A database column for whole numbers refuses `25.0`.
pub fn to_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// Watching a replay or a live match.
pub fn is_spectator(packet: &Object) -> bool {
    get_str(packet, &["player", "team_name"]) == Some("spectator")
        || get(packet, &["player", "team2"]).is_some()
}

/// Playing a custom game or hero demo.
pub fn is_arcade(packet: &Object) -> bool {
    get(packet, &["map", "customgamename"]).is_some_and(|name| name.as_str() != Some(""))
}

/// `is_dev` also accepts custom games, so the bot can be tested in a lobby.
pub fn is_playing_match(packet: &Object, requires_playing: bool, is_dev: bool) -> bool {
    if requires_playing && get_str(packet, &["player", "activity"]) != Some("playing") {
        return false;
    }
    let arcade = is_arcade(packet);
    (is_dev && arcade) || (!arcade && !is_spectator(packet))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Object {
        match value {
            Value::Object(object) => object,
            other => panic!("expected an object, got {other}"),
        }
    }

    #[test]
    fn recognises_an_ordinary_match() {
        let packet = object(json!({
            "map": { "customgamename": "" },
            "player": { "activity": "playing", "team_name": "radiant" }
        }));
        assert!(is_playing_match(&packet, true, false));
    }

    #[test]
    fn rejects_menus_only_when_playing_is_required() {
        let packet = object(json!({ "player": { "activity": "menu" } }));
        assert!(!is_playing_match(&packet, true, false));
        assert!(is_playing_match(&packet, false, false));
    }

    #[test]
    fn rejects_spectators() {
        let by_name = object(json!({
            "player": { "activity": "playing", "team_name": "spectator" }
        }));
        let by_teams = object(json!({ "player": { "activity": "playing", "team2": {} } }));
        assert!(!is_playing_match(&by_name, true, false));
        assert!(!is_playing_match(&by_teams, true, false));
    }

    #[test]
    fn accepts_custom_games_only_in_development() {
        let packet = object(json!({
            "map": { "customgamename": "hero_demo" },
            "player": { "activity": "playing" }
        }));
        assert!(!is_playing_match(&packet, true, false));
        assert!(is_playing_match(&packet, true, true));
    }
}
