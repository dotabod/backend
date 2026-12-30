//! Finds the player a command asks about. Port of `find-gsi-by-account-id.ts` and
//! `get-player-from-args.ts`.

use dotabod_common::i18n::I18n;
use serde_json::{json, Value};

use super::number::parse_number;
use super::parse::is_space;
use crate::heroes::{by_id, by_name, name_or_color, COLORS};
use crate::packet::{get, is_spectator, Object};
use crate::roster::Roster;

/// Who asked for what, and in which language to answer.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub i18n: &'a I18n,
    pub locale: &'a str,
    /// The command as typed, for the error message.
    pub used: &'a str,
    pub args: &'a [String],
}

#[derive(Debug, Default, PartialEq)]
pub struct Found<'a> {
    pub account_id: Option<u32>,
    pub hero_id: Option<u32>,
    /// The place in the roster. `None` for the streamer.
    pub index: Option<usize>,
    pub is_streamer: bool,
    /// Whether there is anything about a hero, even if none is picked yet.
    pub has_hero: bool,
    /// What Dota sent about the player, if this packet has it.
    pub player: Option<&'a Value>,
    pub hero: Option<&'a Value>,
    pub items: Option<&'a Value>,
}

impl Found<'_> {
    pub fn hero_name(&self) -> &'static str {
        name_or_color(self.hero_id.unwrap_or_default(), self.index).unwrap_or_default()
    }
}

/// `Err` holds the answer for the viewer. The roster is only used when there are arguments.
pub fn find<'a>(
    packet: Option<&'a Object>,
    roster: &Roster,
    request: Request<'_>,
) -> Result<Found<'a>, String> {
    let asked = match request.args {
        [] => None,
        args => Some(requested(roster, args).ok_or_else(|| request.explain(roster))?),
    };
    if let Some(packet) = packet.filter(|packet| is_spectator(packet)) {
        return Ok(find_spectated(packet, roster, asked.map(|(index, _)| index)));
    }
    let part = |name| packet.and_then(|packet| packet.get(name));
    let own_account = part("player").and_then(|player| id(&player["accountid"]));
    let Some((index, typed_hero)) = asked else {
        let hero = part("hero");
        return Ok(Found {
            account_id: own_account,
            hero_id: hero.and_then(|hero| id(&hero["id"])),
            index: None,
            is_streamer: true,
            has_hero: hero.is_some(),
            player: part("player"),
            hero,
            items: part("items"),
        });
    };
    let (account_id, hero_id) = match roster.players.get(index) {
        Some(player) => (player.account_id, player.hero_id),
        None => (own_account, typed_hero),
    };
    if account_id.is_none() && hero_id.is_none() {
        let options = json!({ "emote": "PauseChamp" });
        return Err(request.i18n.t(request.locale, "missingMatchData", &options));
    }
    Ok(Found { account_id, hero_id, index: Some(index), has_hero: true, ..Found::default() })
}

fn find_spectated<'a>(packet: &'a Object, roster: &Roster, asked: Option<usize>) -> Found<'a> {
    let account = match asked {
        // Bots have account 0, so this finds the first bot for any of them, like Node.
        Some(index) => roster
            .players
            .get(index)
            .map(|player| player.account_id.map(f64::from).unwrap_or_default()),
        None => get(packet, &["player", "accountid"])
            .and_then(number)
            .or_else(|| watched_account(packet)),
    };
    let account_id = account.and_then(|account| id(&account.into()));
    let index = account.and_then(|account| {
        (0..COLORS.len()).find(|index| {
            let player = seat(packet, "player", *index);
            player.and_then(|player| number(&player["accountid"])) == Some(account)
        })
    });
    let Some(index) = index else {
        return Found { account_id, ..Found::default() };
    };
    let hero = seat(packet, "hero", index);
    Found {
        account_id,
        hero_id: hero.and_then(|hero| id(&hero["id"])),
        index: Some(index),
        is_streamer: false,
        has_hero: hero.is_some(),
        player: seat(packet, "player", index),
        hero,
        items: seat(packet, "items", index),
    }
}

/// The account of the selected player, or else of the first one with a hero.
fn watched_account(packet: &Object) -> Option<f64> {
    let team = |name| get(packet, &["hero", name]).and_then(Value::as_object);
    let teams = [("team2", team("team2")?), ("team3", team("team3")?)];
    let heroes = || {
        teams
            .iter()
            .flat_map(|(team, heroes)| heroes.iter().map(move |(key, hero)| (*team, key, hero)))
    };
    let (team, key, _) = heroes()
        .find(|(_, _, hero)| hero["selected_unit"] == true)
        .or_else(|| heroes().find(|(_, _, hero)| id(&hero["id"]).is_some()))?;
    get(packet, &["player", team, key, "accountid"]).and_then(number)
}

/// Spectators get Radiant as `team2` and Dire as `team3`.
fn seat<'a>(packet: &'a Object, part: &str, index: usize) -> Option<&'a Value> {
    let team = if index < 5 { "team2" } else { "team3" };
    get(packet, &[part, team, &format!("player{index}")])
}

/// The place in the roster and the hero that the viewer typed: a slot, a color or a hero.
fn requested(roster: &Roster, args: &[String]) -> Option<(usize, Option<u32>)> {
    let heroes: Vec<_> =
        roster.players.iter().map(|player| player.hero_id.unwrap_or_default()).collect();
    let first = args.first()?.to_lowercase();
    let hero = by_name(&args.concat(), &heroes).map(|hero| hero.id);
    let slot = parse_number(&first).filter(|slot| (1.0..=10.0).contains(slot));
    let index = match slot {
        Some(slot) if slot.fract() == 0.0 => slot as usize - 1,
        // Nobody sits between two slots.
        Some(_) => COLORS.len(),
        None => COLORS
            .iter()
            .position(|color| color.eq_ignore_ascii_case(first.trim_matches(is_space)))
            .or_else(|| heroes.iter().position(|id| Some(*id) == hero))?,
    };
    Some((index, hero))
}

impl Request<'_> {
    /// Says what can be typed: the heroes in the match, or the colors.
    fn explain(&self, roster: &Roster) -> String {
        let names: Vec<_> = roster
            .players
            .iter()
            .map(|player| player.hero_id.and_then(by_id).map_or("", |hero| &hero.name))
            .collect();
        let heroes = names.join(" · ");
        if !heroes.is_empty() {
            let options = json!({ "command": self.used, "heroList": heroes });
            return self.i18n.t(self.locale, "invalidHero", &options);
        }
        let options = json!({ "colorList": COLORS.join(" · "), "command": self.used });
        self.i18n.t(self.locale, "invalidColorNew", &options)
    }
}

/// Dota sends account IDs as text.
fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| parse_number(value.as_str()?))
}

/// Zero and negative IDs mean "none".
fn id(value: &Value) -> Option<u32> {
    let number = number(value)?;
    (number >= 1.0 && number <= f64::from(u32::MAX)).then_some(number as u32)
}

#[cfg(test)]
mod tests {
    use super::super::testing::english;
    use super::*;
    use crate::roster::{Player, Source};

    fn object(value: Value) -> Object {
        value.as_object().expect("an object").clone()
    }

    fn roster(players: &[(u32, u32)]) -> Roster {
        let players = players
            .iter()
            .map(|(account_id, hero_id)| Player {
                account_id: Some(*account_id).filter(|id| *id != 0),
                hero_id: Some(*hero_id).filter(|id| *id != 0),
                ..Player::default()
            })
            .collect();
        Roster { players, source: Source::SourceTv, heroes_status: None }
    }

    fn look<'a>(packet: &'a Object, roster: &Roster, typed: &str) -> Result<Found<'a>, String> {
        let args: Vec<_> = typed.split_whitespace().map(str::to_owned).collect();
        let i18n = english();
        find(
            Some(packet),
            roster,
            Request { i18n: &i18n, locale: "en", used: "items", args: &args },
        )
    }

    #[test]
    fn describes_the_streamer_without_arguments() {
        let packet = object(json!({
            "hero": { "id": 74 }, "items": {}, "player": { "accountid": "123456", "gpm": 400 }
        }));
        let found = look(&packet, &Roster::default(), "").unwrap();
        assert!(found.is_streamer);
        assert_eq!((found.account_id, found.hero_id, found.index), (Some(123_456), Some(74), None));
        assert_eq!(found.player.unwrap()["gpm"], 400);
        assert_eq!(found.hero_name(), "Invoker");

        let picking = object(json!({ "hero": { "id": -1 }, "player": {} }));
        let found = look(&picking, &Roster::default(), "").unwrap();
        assert_eq!((found.is_streamer, found.account_id, found.hero_id), (true, None, None));
        assert_eq!(found.hero_name(), "Unknown");
    }

    #[test]
    fn finds_players_by_slot_color_and_hero() {
        let packet = object(json!({ "hero": { "id": 1 }, "player": { "accountid": "9" } }));
        let players = roster(&[(9, 1), (8, 2), (0, 0)]);
        for typed in ["2", "teal", "TEAL", "axe", "2 3d"] {
            let found = look(&packet, &players, typed).unwrap();
            assert_eq!((found.account_id, found.index), (Some(8), Some(1)), "{typed}");
            assert_eq!((found.hero_name(), found.is_streamer), ("Axe", false));
        }
    }

    #[test]
    fn uses_the_streamers_account_for_a_slot_outside_the_roster() {
        let packet = object(json!({ "hero": { "id": 1 }, "player": { "accountid": "9" } }));
        let found = look(&packet, &roster(&[(9, 1), (8, 2)]), "5").unwrap();
        assert_eq!((found.account_id, found.hero_id, found.index), (Some(9), None, Some(4)));
        assert_eq!(found.hero_name(), "Orange");
    }

    #[test]
    fn explains_what_can_be_typed() {
        let packet = object(json!({ "hero": { "id": 1 } }));
        let error = look(&packet, &roster(&[(9, 1), (8, 2)]), "pudge").unwrap_err();
        assert_eq!(error, "Invalid hero specified. Try `!items x` from Anti-Mage · Axe");
        let error = look(&packet, &Roster::default(), "pudge").unwrap_err();
        assert!(error.starts_with("Invalid command. Try `!items crystal maiden`"), "{error}");
        assert!(error.ends_with(
            "from Blue · Teal · Purple · Yellow · Orange · Pink · Olive · Cyan · Green · Brown"
        ));
    }

    #[test]
    fn says_when_nothing_is_known_about_a_player() {
        let packet = object(json!({ "hero": { "id": 1 }, "player": {} }));
        let error = look(&packet, &roster(&[(9, 1), (0, 0)]), "2").unwrap_err();
        assert_eq!(error, "Waiting for current match data PauseChamp");
    }

    #[test]
    fn does_not_guess_a_player_from_an_unknown_hero() {
        let packet = object(json!({}));
        let error = look(&packet, &roster(&[(9, 1), (0, 0)]), "nobody").unwrap_err();
        assert_eq!(error, "Invalid hero specified. Try `!items x` from Anti-Mage · ");
    }

    fn spectating(heroes: Value) -> (Object, Roster) {
        let packet = object(json!({
            "hero": heroes,
            "items": { "team2": { "player1": { "slot0": { "name": "item_blink" } } } },
            "player": {
                "team2": { "player0": { "accountid": 111 }, "player1": { "accountid": "222" } },
                "team3": { "player5": { "accountid": 555 } }
            }
        }));
        let seats = [("team2", 0, 111), ("team2", 1, 222), ("team3", 5, 555)];
        let players = seats
            .into_iter()
            .filter_map(|(team, slot, account)| {
                let hero = &packet["hero"][team][format!("player{slot}")];
                hero.is_object().then(|| Player {
                    account_id: Some(account),
                    hero_id: id(&hero["id"]),
                    selected: hero["selected_unit"] == true,
                    slot: Some(slot),
                    ..Player::default()
                })
            })
            .collect();
        (packet, Roster { players, source: Source::Spectator, heroes_status: None })
    }

    #[test]
    fn follows_the_player_a_spectator_watches() {
        let (packet, roster) = spectating(json!({
            "team2": { "player0": { "id": 74 }, "player1": { "id": 22, "selected_unit": true } },
            "team3": {}
        }));
        let found = look(&packet, &roster, "").unwrap();
        assert_eq!((found.account_id, found.hero_id, found.index), (Some(222), Some(22), Some(1)));
        assert_eq!(found.items.unwrap()["slot0"]["name"], "item_blink");
        assert!(!found.is_streamer);
        assert_eq!(look(&packet, &roster, "invoker").unwrap().account_id, Some(111));
    }

    #[test]
    fn falls_back_to_the_first_picked_hero_while_spectating() {
        let (packet, roster) = spectating(json!({
            "team2": { "player0": { "id": -1 }, "player1": { "id": 22 } }, "team3": {}
        }));
        assert_eq!(look(&packet, &roster, "").unwrap().account_id, Some(222));
        let (packet, roster) =
            spectating(json!({ "team2": {}, "team3": { "player5": { "id": 30 } } }));
        let found = look(&packet, &roster, "").unwrap();
        assert_eq!((found.hero_id, found.index), (Some(30), Some(5)));
        let (packet, roster) =
            spectating(json!({ "team2": { "player0": { "id": -1 } }, "team3": {} }));
        assert_eq!(look(&packet, &roster, "").unwrap(), Found::default());
    }
}
