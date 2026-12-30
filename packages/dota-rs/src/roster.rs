//! Works out who is playing in a match. Port of `lib/matchData`.

use std::future::Future;

use serde_json::Value;

use crate::heroes::name_or_color;
use crate::packet::{get, get_str, is_spectator, Object};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Source {
    /// A spectating client sees all ten players.
    Spectator,
    /// Valve's list of games that can be watched.
    SourceTv,
    /// Read from a clip of the stream.
    VisionHeroes,
    /// Read from a clip of the draft, which shows names only.
    VisionDraft,
    /// Only the streamer is known.
    OwnPacket,
    #[default]
    None,
}

/// Why Vision has names but no heroes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HeroesStatus {
    Waiting,
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Player {
    pub slot: Option<usize>,
    pub account_id: Option<u32>,
    pub hero_id: Option<u32>,
    pub name: Option<String>,
    pub rank: Option<f64>,
    /// The player a spectator is looking at.
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Roster {
    pub players: Vec<Player>,
    pub source: Source,
    pub heroes_status: Option<HeroesStatus>,
}

/// Where rosters come from besides the packet itself.
pub trait Lookup: Sync {
    type Error;

    /// The stored `delayedGames` document.
    fn game(
        &self,
        match_id: &str,
    ) -> impl Future<Output = Result<Option<Value>, Self::Error>> + Send;

    /// Vision's answer, or `None` if it has none or cannot be reached.
    fn vision(&self, match_id: &str) -> impl Future<Output = Option<Value>> + Send;
}

/// Uses the first source that knows any player.
pub async fn resolve<L: Lookup>(packet: &Object, lookup: &L) -> Result<Roster, L::Error> {
    let match_id = get_str(packet, &["map", "matchid"]).filter(|id| !id.is_empty() && *id != "0");
    let mut vision = None;
    let mut roster = from_spectator(packet);
    if let (None, Some(match_id)) = (&roster, match_id) {
        roster = lookup.game(match_id).await?.as_ref().and_then(from_game);
        if roster.is_none() {
            vision = lookup.vision(match_id).await;
            roster = vision.as_ref().and_then(|answer| from_vision(answer, packet));
        }
    }
    let Some(mut roster) = roster.or_else(|| from_own_packet(packet)) else {
        return Ok(Roster::default());
    };
    // SourceTV accounts are certain, so never attach a name read from an image to them.
    if matches!(roster.source, Source::Spectator | Source::OwnPacket) && roster.lacks_names() {
        if let (None, Some(match_id)) = (&vision, match_id) {
            vision = lookup.vision(match_id).await;
        }
        if let Some(seen) = vision.as_ref().and_then(|answer| from_vision(answer, packet)) {
            roster.add_names(&seen);
        }
    }
    roster.players.retain(Player::is_known);
    Ok(if roster.players.is_empty() { Roster::default() } else { roster })
}

impl Player {
    fn is_known(&self) -> bool {
        self.account_id.is_some() || self.hero_id.is_some() || self.has_name()
    }

    fn has_name(&self) -> bool {
        self.name.as_ref().is_some_and(|name| !name.is_empty())
    }
}

impl Roster {
    fn new(source: Source, players: Vec<Player>) -> Option<Self> {
        (!players.is_empty()).then_some(Self { players, source, heroes_status: None })
    }

    /// Everyone in a stored `delayedGames` document.
    pub fn of_game(game: &Value) -> Self {
        let mut roster = from_game(game).unwrap_or_default();
        roster.players.retain(Player::is_known);
        roster
    }

    fn lacks_names(&self) -> bool {
        self.players.iter().any(|player| player.hero_id.is_some() && !player.has_name())
    }

    fn add_names(&mut self, seen: &Self) {
        if seen.source != Source::VisionHeroes {
            return;
        }
        for player in &mut self.players {
            if player.hero_id.is_none() || player.has_name() {
                continue;
            }
            let same_hero = |other: &&Player| other.hero_id == player.hero_id && other.has_name();
            if let Some(other) = seen.players.iter().rev().find(same_hero) {
                player.name.clone_from(&other.name);
            }
        }
    }

    /// The place in the roster of a player in a game event, or the event's own ID.
    pub fn event_index(&self, player_id: usize) -> usize {
        self.players.iter().position(|player| player.slot == Some(player_id)).unwrap_or(player_id)
    }

    /// The hero, or slot color, to name in chat for a player in a game event. Dota shuffles
    /// these IDs in high-MMR games, so there only a player found by slot is named.
    pub fn event_hero(&self, player_id: usize, high_mmr: bool) -> Option<&'static str> {
        let found = self.players.iter().any(|player| player.slot == Some(player_id));
        let index = self.event_index(player_id);
        let hero_id = self.players.get(index).and_then(|player| player.hero_id);
        if high_mmr && (!found || hero_id.is_none()) {
            return None;
        }
        name_or_color(hero_id.unwrap_or_default(), Some(index))
    }
}

fn from_spectator(packet: &Object) -> Option<Roster> {
    if !is_spectator(packet) {
        return None;
    }
    let team = |name| get(packet, &["hero", name]).and_then(Value::as_object);
    let (radiant, dire) = (team("team2")?, team("team3")?);
    let mut players = Vec::new();
    for (name, heroes) in [("team2", radiant), ("team3", dire)] {
        for (key, hero) in heroes {
            players.push(Player {
                account_id: get(packet, &["player", name, key, "accountid"]).and_then(id),
                hero_id: id(&hero["id"]),
                selected: hero["selected_unit"] == true,
                slot: key.trim_start_matches("player").parse().ok(),
                ..Player::default()
            });
        }
    }
    Roster::new(Source::Spectator, players)
}

/// Live stats list two teams. The SourceTV feed lists players without slots.
fn from_game(game: &Value) -> Option<Roster> {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let (teams, flat) = (list(&game["teams"]), list(&game["players"]));
    let players = if teams.is_empty() {
        flat.iter()
            .map(|player| Player {
                account_id: id(&player["accountid"]),
                hero_id: id(&player["heroid"]),
                name: player["player_name"].as_str().map(str::to_owned),
                ..Player::default()
            })
            .collect()
    } else {
        let complete = teams.len() == 2;
        let listed_hero = |account_id: Option<u32>| {
            let listed = flat.iter().find(|player| id(&player["accountid"]) == account_id)?;
            id(&listed["heroid"])
        };
        teams
            .iter()
            .flat_map(|team| list(&team["players"]))
            .map(|player| {
                let account_id = id(&player["accountid"]);
                let hero_id = id(&player["heroid"]);
                Player {
                    account_id,
                    hero_id: hero_id.or_else(|| listed_hero(account_id).filter(|_| complete)),
                    slot: slot(&player["playerid"]).filter(|_| complete),
                    ..Player::default()
                }
            })
            .collect()
    };
    Roster::new(Source::SourceTv, players)
}

fn from_vision(answer: &Value, packet: &Object) -> Option<Roster> {
    let status = match answer["heroes_status"].as_str() {
        Some("waiting") => Some(HeroesStatus::Waiting),
        Some("failed") => Some(HeroesStatus::Failed),
        _ => None,
    };
    let own_hero = get(packet, &["hero", "id"]).and_then(id);
    let heroes = answer["heroes"].as_array().map(Vec::as_slice).unwrap_or_default();
    if heroes.is_empty() {
        let names = answer["draft_player_order"].as_array()?.iter().filter_map(Value::as_str);
        let players = names
            .filter(|name| !name.trim().is_empty())
            .map(|name| Player { name: Some(name.to_owned()), ..Player::default() })
            .collect();
        let mut roster = Roster::new(Source::VisionDraft, players)?;
        roster.heroes_status = status.or(Some(HeroesStatus::Waiting));
        return Some(roster);
    }
    let misread = own_hero.and_then(|own_hero| misread_slot(heroes, own_hero));
    let own = |key| get(packet, &["player", key]);
    let players = heroes
        .iter()
        .enumerate()
        .map(|(index, hero)| {
            let hero_id = if misread == Some(index) { own_hero } else { id(&hero["hero_id"]) };
            let rank = hero["rank"].as_f64();
            if hero_id.is_some() && hero_id == own_hero {
                return Player {
                    account_id: own("accountid").and_then(id),
                    hero_id,
                    name: own("name").and_then(Value::as_str).map(str::to_owned),
                    rank,
                    slot: own("id").and_then(slot),
                    ..Player::default()
                };
            }
            let name = hero["player_name"].as_str().map(str::to_owned);
            Player { hero_id, name, rank, slot: slot(&hero["player_id"]), ..Player::default() }
        })
        .collect();
    let mut roster = Roster::new(Source::VisionHeroes, players)?;
    roster.heroes_status = status;
    Some(roster)
}

/// Dota reports the streamer's own hero, so if Vision did not see it, one slot is wrong. The
/// one it was least sure about is almost always the culprit. With several heroes unknown it
/// could be any of them.
fn misread_slot(heroes: &[Value], own_hero: u32) -> Option<usize> {
    let ids = || heroes.iter().map(|hero| id(&hero["hero_id"]));
    if ids().any(|hero| hero == Some(own_hero)) || ids().filter(Option::is_none).count() > 1 {
        return None;
    }
    let score = |index: &usize| heroes[*index]["match_score"].as_f64().unwrap_or(1.0);
    (0..heroes.len()).min_by(|a, b| score(a).total_cmp(&score(b)))
}

fn from_own_packet(packet: &Object) -> Option<Roster> {
    let player = Player {
        account_id: get(packet, &["player", "accountid"]).and_then(id),
        hero_id: get(packet, &["hero", "id"]).and_then(id),
        ..Player::default()
    };
    player.is_known().then(|| Roster::new(Source::OwnPacket, vec![player]))?
}

/// A number, or text holding one. Dota sends account IDs as text.
fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

/// Zero and negative IDs mean "none".
fn id(value: &Value) -> Option<u32> {
    number(value).filter(|id| *id >= 1.0 && *id <= f64::from(u32::MAX)).map(|id| id as u32)
}

fn slot(value: &Value) -> Option<usize> {
    number(value).filter(|slot| (0.0..=255.0).contains(slot)).map(|slot| slot as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::convert::Infallible;

    #[derive(Default)]
    struct Fake {
        game: Option<Value>,
        vision: Option<Value>,
    }

    impl Lookup for Fake {
        type Error = Infallible;

        async fn game(&self, _match_id: &str) -> Result<Option<Value>, Infallible> {
            Ok(self.game.clone())
        }

        async fn vision(&self, _match_id: &str) -> Option<Value> {
            self.vision.clone()
        }
    }

    async fn roster(packet: Value, lookup: &Fake) -> Roster {
        let Ok(roster) = resolve(packet.as_object().expect("an object"), lookup).await;
        roster
    }

    fn own(hero_id: i32) -> Value {
        json!({
            "hero": { "id": hero_id },
            "map": { "matchid": "7" },
            "player": { "accountid": "42", "name": "Me" }
        })
    }

    fn vision(heroes: &[(u32, f64, &str)]) -> Fake {
        let heroes: Vec<_> = heroes
            .iter()
            .enumerate()
            .map(|(slot, (hero, score, name))| {
                json!({
                    "hero_id": hero, "match_score": score, "player_id": slot, "player_name": name
                })
            })
            .collect();
        Fake { vision: Some(json!({ "heroes": heroes, "match_id": "7" })), ..Fake::default() }
    }

    #[tokio::test]
    async fn prefers_a_spectator_packet_and_adds_names_from_vision() {
        let packet = json!({
            "hero": {
                "team2": { "player0": { "id": 1, "selected_unit": true } },
                "team3": { "player5": { "id": 2 } }
            },
            "map": { "matchid": "7" },
            "player": { "team2": { "player0": { "accountid": "11" } }, "team3": {} }
        });
        let roster = roster(packet, &vision(&[(1, 0.9, "A"), (3, 0.9, "C")])).await;
        assert_eq!(roster.source, Source::Spectator);
        let [first, second] = roster.players.as_slice() else { panic!("two players") };
        assert_eq!((first.account_id, first.slot, first.selected), (Some(11), Some(0), true));
        assert_eq!(first.name.as_deref(), Some("A"));
        assert_eq!((second.account_id, second.slot, second.name.clone()), (None, Some(5), None));
    }

    #[tokio::test]
    async fn reads_both_kinds_of_stored_game() {
        let teams = json!({
            "players": [{ "accountid": "12", "heroid": 9 }],
            "teams": [
                { "players": [{ "accountid": 11, "heroid": 1, "playerid": 0 }] },
                { "players": [{ "accountid": 12, "heroid": 0, "playerid": 5 }] }
            ]
        });
        let found = roster(own(1), &Fake { game: Some(teams), ..Fake::default() }).await;
        assert_eq!(found.source, Source::SourceTv);
        assert_eq!((found.players[1].hero_id, found.players[1].slot), (Some(9), Some(5)));

        let flat = json!({ "players": [{ "accountid": 11, "heroid": 1 }, { "accountid": 0 }] });
        let found = roster(own(1), &Fake { game: Some(flat), ..Fake::default() }).await;
        assert_eq!(found.players.len(), 1);
        assert_eq!((found.players[0].slot, found.players[0].name.clone()), (None, None));
    }

    #[tokio::test]
    async fn corrects_the_least_certain_hero_with_the_streamers_own() {
        let found = roster(own(5), &vision(&[(1, 0.9, "A"), (2, 0.4, "B")])).await;
        assert_eq!(found.source, Source::VisionHeroes);
        assert_eq!(found.players[0].name.as_deref(), Some("A"));
        assert_eq!((found.players[1].hero_id, found.players[1].account_id), (Some(5), Some(42)));
        assert_eq!(found.players[1].name.as_deref(), Some("Me"));

        let unsure = roster(own(5), &vision(&[(0, 0.1, "A"), (0, 0.2, "B")])).await;
        assert!(unsure.players.iter().all(|player| player.hero_id.is_none()));
    }

    #[tokio::test]
    async fn uses_draft_names_until_heroes_are_known() {
        let answer = json!({ "draft_player_order": ["A", null, " "], "match_id": "7" });
        let found = roster(own(-1), &Fake { vision: Some(answer), ..Fake::default() }).await;
        assert_eq!(found.source, Source::VisionDraft);
        assert_eq!(found.heroes_status, Some(HeroesStatus::Waiting));
        assert_eq!(found.players.len(), 1);
    }

    #[tokio::test]
    async fn falls_back_to_the_streamer_and_then_to_nobody() {
        let found = roster(own(5), &Fake::default()).await;
        assert_eq!(found.source, Source::OwnPacket);
        assert_eq!((found.players[0].account_id, found.players[0].hero_id), (Some(42), Some(5)));
        assert_eq!(roster(json!({}), &Fake::default()).await, Roster::default());
    }

    #[test]
    fn names_event_heroes_only_when_certain_at_high_mmr() {
        let player = |slot, hero_id| Player { slot, hero_id, ..Player::default() };
        let by_slot = Roster {
            players: vec![player(Some(3), Some(1)), player(Some(4), None)],
            ..Roster::default()
        };
        assert_eq!(by_slot.event_hero(3, true), Some("Anti-Mage"));
        assert_eq!(by_slot.event_hero(4, true), None);
        assert_eq!(by_slot.event_hero(4, false), Some("Teal"));
        assert_eq!(by_slot.event_hero(9, true), None);
        assert_eq!(by_slot.event_hero(9, false), Some("Brown"));
    }
}
