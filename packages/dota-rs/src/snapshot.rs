//! Remembers a match's last good score, because Dota clears it when the streamer leaves.
//! Port of `build-unresolved-snapshot.ts`.

use crate::packet::{get, get_str, Object};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub match_id: String,
    pub hero_name: Option<String>,
    pub kills: Option<f64>,
    pub deaths: Option<f64>,
    pub assists: Option<f64>,
    pub duration: Option<f64>,
    pub radiant_score: Option<f64>,
    pub dire_score: Option<f64>,
}

impl Snapshot {
    /// Adds a packet from the match. A different `match_id` starts over.
    pub fn record(&mut self, match_id: &str, packet: &Object) {
        if self.match_id != match_id {
            *self = Self { match_id: match_id.to_owned(), ..Self::default() };
        }
        if let Some(hero) = live_hero(packet) {
            self.hero_name = Some(hero.to_owned());
        }
        self.raise(packet);
    }

    /// What to store when the streamer leaves early. The remembered hero wins, since the live
    /// packet may already show the next one.
    pub fn finish(mut self, packet: &Object) -> Self {
        self.hero_name = self.hero_name.or_else(|| live_hero(packet).map(str::to_owned));
        self.raise(packet);
        self
    }

    /// These numbers never fall during a match, so a lower one is a cleared packet.
    fn raise(&mut self, packet: &Object) {
        for (value, path) in [
            (&mut self.kills, ["player", "kills"]),
            (&mut self.deaths, ["player", "deaths"]),
            (&mut self.assists, ["player", "assists"]),
            (&mut self.duration, ["map", "game_time"]),
            (&mut self.radiant_score, ["map", "radiant_score"]),
            (&mut self.dire_score, ["map", "dire_score"]),
        ] {
            if let Some(live) = get(packet, &path).and_then(|live| live.as_f64()) {
                *value = Some(value.map_or(live, |stored| stored.max(live)));
            }
        }
    }
}

fn live_hero(packet: &Object) -> Option<&str> {
    get_str(packet, &["hero", "name"]).filter(|name| !name.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn packet(hero: &str, kills: u32, time: u32) -> Object {
        let packet = json!({
            "hero": { "name": hero }, "map": { "game_time": time }, "player": { "kills": kills }
        });
        packet.as_object().expect("an object").clone()
    }

    #[test]
    fn ignores_a_cleared_packet() {
        let mut snapshot = Snapshot::default();
        snapshot.record("1", &packet("npc_dota_hero_lion", 4, 900));
        snapshot.record("1", &packet("", 0, 0));
        assert_eq!(snapshot.hero_name.as_deref(), Some("npc_dota_hero_lion"));
        assert_eq!((snapshot.kills, snapshot.duration), (Some(4.0), Some(900.0)));
        assert_eq!(snapshot.deaths, None);
    }

    #[test]
    fn starts_over_for_a_new_match() {
        let mut snapshot = Snapshot::default();
        snapshot.record("1", &packet("npc_dota_hero_lion", 4, 900));
        snapshot.record("2", &packet("", 0, 1));
        assert_eq!((snapshot.hero_name, snapshot.kills), (None, Some(0.0)));
    }

    #[test]
    fn keeps_the_remembered_hero_when_finishing() {
        let mut snapshot = Snapshot::default();
        snapshot.record("1", &packet("npc_dota_hero_lion", 4, 900));
        let last = snapshot.finish(&packet("npc_dota_hero_axe", 5, 0));
        assert_eq!(last.hero_name.as_deref(), Some("npc_dota_hero_lion"));
        assert_eq!((last.kills, last.duration), (Some(5.0), Some(900.0)));
        let unseen = Snapshot::default().finish(&packet("npc_dota_hero_axe", 0, 0));
        assert_eq!(unseen.hero_name.as_deref(), Some("npc_dota_hero_axe"));
    }
}
