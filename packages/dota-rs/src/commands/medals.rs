//! What `!np`, `!gm` and `!avg` check first, and the list of medals. Port of `clipping-note.ts`
//! and `medals.ts`.

use std::cmp::Ordering;

use serde_json::{json, Value};

use super::answers::Ask;
use crate::heroes::name_or_color;

const RANKS: [&str; 7] =
    ["Herald", "Guardian", "Crusader", "Archon", "Legend", "Ancient", "Divine"];
const UNCALIBRATED: &str = "Uncalibrated";
const IMMORTAL: &str = "Immortal";

/// `Err` holds the answer when the players of the match cannot be known.
pub fn check_match(ask: &Ask<'_>) -> Result<(), String> {
    if ask.streamer.steam_id.is_none() {
        return Err(ask.no_steam_account());
    }
    if ask.current.packet.is_some() && ask.current.roster_match_id().is_none() {
        let custom = ask.current.is_custom_game();
        let key = if custom { "customGameNoRoster" } else { "gameNotFound" };
        return Err(ask.t(key, json!({})));
    }
    Ok(())
}

/// The best players are only known from clips of the stream. Explains it if the streamer turned
/// those off. Send it without a suggestion, because related commands have no data either.
pub fn clipping_note(ask: &Ask<'_>) -> Option<String> {
    let streamer = ask.streamer;
    if !streamer.is_on("disableAutoClipping") || !streamer.is_high_mmr() {
        return None;
    }
    // Without any source the roster still holds the streamer.
    let knows_others = ask
        .roster
        .players
        .iter()
        .any(|player| player.hero_id.is_some() && player.account_id != streamer.steam_id);
    (!knows_others).then(|| ask.t("clippingDisabled", json!({})))
}

/// A player's rank, in the order of the roster.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    pub rank_tier: f64,
    /// Zero without a place on the leaderboard.
    pub leaderboard_rank: f64,
}

/// `names` are rows of the `medals` collection, and `average` is the average rank as text.
pub fn list(ask: &Ask<'_>, cards: &[Card], names: &[Value], average: &str) -> String {
    let mut medals: Vec<(String, Vec<&str>)> = Vec::new();
    for (index, player) in ask.roster.players.iter().enumerate() {
        // Node prints a missing card like this.
        let medal = cards.get(index).map_or_else(
            || "undefined".to_owned(),
            |card| {
                let known =
                    names.iter().find(|row| row["rank_tier"].as_f64() == Some(card.rank_tier));
                match known.and_then(|row| row["name"].as_str()) {
                    None => ask.t("unknown", json!({})),
                    Some(_) if card.leaderboard_rank > 0.0 => format!("#{}", card.leaderboard_rank),
                    Some(name) => name.to_owned(),
                }
            },
        );
        let hero = name_or_color(player.hero_id.unwrap_or_default(), Some(index));
        let hero = hero.unwrap_or_default();
        match medals.iter_mut().find(|(listed, _)| *listed == medal) {
            Some((_, heroes)) => heroes.push(hero),
            None => medals.push((medal, vec![hero])),
        }
    }
    sort_like_node(&mut medals, |(a, _), (b, _)| compare(a, b));
    let list: Vec<_> =
        medals.iter().map(|(medal, heroes)| format!("{}: {medal}", heroes.join(", "))).collect();
    format!("[{average} avg] {}", list.join(" · "))
}

fn compare(a: &str, b: &str) -> Ordering {
    if a == UNCALIBRATED {
        return Ordering::Less;
    }
    if b == UNCALIBRATED {
        return Ordering::Greater;
    }
    match (position(a), position(b)) {
        (Some(a), Some(b)) => return a.cmp(&b),
        (Some(_), None) => return Ordering::Less,
        (None, Some(_)) => return Ordering::Greater,
        (None, None) => {}
    }
    if a == IMMORTAL {
        return Ordering::Less;
    }
    if b == IMMORTAL {
        return Ordering::Greater;
    }
    let place = |medal: &str| medal.strip_prefix('#').and_then(|place| place.parse::<u32>().ok());
    // A place and an unknown medal have no order.
    place(a).zip(place(b)).map_or(Ordering::Equal, |(a, b)| b.cmp(&a))
}

/// Medals have up to five stars here. Higher ones from Valve count as unknown.
fn position(medal: &str) -> Option<usize> {
    let (name, stars) = medal.split_once('☆')?;
    let stars: usize = stars.parse().ok().filter(|stars| (1..=5).contains(stars))?;
    Some(RANKS.iter().position(|rank| *rank == name)? * 5 + stars)
}

/// Sorts like V8 does for short lists. `compare` contradicts itself for unknown medals, so the
/// result depends on the method, and the sort in the standard library may panic.
fn sort_like_node<T>(items: &mut Vec<T>, compare: impl Fn(&T, &T) -> Ordering) {
    if items.len() < 2 {
        return;
    }
    let descends = |items: &[T], index: usize| compare(&items[index], &items[index - 1]).is_lt();
    let falling = descends(items, 1);
    let sorted =
        (2..items.len()).find(|index| descends(items, *index) != falling).unwrap_or(items.len());
    if falling {
        items[..sorted].reverse();
    }
    for index in sorted..items.len() {
        let item = items.remove(index);
        let (mut left, mut right) = (0, index);
        while left < right {
            let middle = left.midpoint(right);
            if compare(&item, &items[middle]).is_lt() {
                right = middle;
            } else {
                left = middle + 1;
            }
        }
        items.insert(left, item);
    }
}

#[cfg(test)]
mod tests {
    use super::super::current::Current;
    use super::super::testing::{english, pro};
    use super::*;
    use crate::roster::{Player, Roster, Source};
    use crate::streamer::Streamer;

    fn roster(players: &[(u32, u32)]) -> Roster {
        let known = |id: u32| Some(id).filter(|id| *id != 0);
        let players = players.iter().map(|(account, hero)| Player {
            account_id: known(*account),
            hero_id: known(*hero),
            ..Player::default()
        });
        Roster { players: players.collect(), source: Source::SourceTv, heroes_status: None }
    }

    fn with_ask<T>(streamer: &Streamer, roster: &Roster, check: impl Fn(&Ask<'_>) -> T) -> T {
        check(&Ask {
            i18n: &english(),
            streamer,
            current: Current { packet: None, fresh: true, is_dev: false },
            roster,
            used: "gm",
            args: &[],
            multi_account: false,
        })
    }

    #[test]
    fn explains_missing_players_only_without_clips_at_high_mmr() {
        let note = |mmr, clips_off, players: &[(u32, u32)]| {
            let settings = [("disableAutoClipping", json!(clips_off))];
            let streamer = Streamer { mmr, steam_id: Some(1), ..pro(&settings) };
            with_ask(&streamer, &roster(players), |ask| clipping_note(ask).is_some())
        };
        assert!(note(9000.0, true, &[]) && note(9000.0, true, &[(1, 14)]));
        assert!(!note(9000.0, false, &[]) && !note(5000.0, true, &[]));
        assert!(!note(9000.0, true, &[(1, 14), (0, 5)]));
    }

    #[test]
    fn groups_and_sorts_medals() {
        let names: Vec<_> = [(0, UNCALIBRATED), (11, "Herald☆1"), (77, "Divine☆7"), (80, IMMORTAL)]
            .iter()
            .map(|(tier, name)| json!({ "name": name, "rank_tier": tier }))
            .collect();
        let cards: Vec<_> = [(80, 7), (80, 0), (11, 0), (0, 0), (80, 400), (11, 0), (50, 0)]
            .iter()
            .map(|(tier, place)| Card {
                rank_tier: f64::from(*tier),
                leaderboard_rank: f64::from(*place),
            })
            .collect();
        let players = roster(&[(1, 1), (2, 2), (3, 3), (4, 0), (5, 5), (6, 6), (7, 7), (8, 8)]);
        let text = with_ask(&pro(&[]), &players, |ask| list(ask, &cards, &names, "4000"));
        assert_eq!(
            text,
            "[4000 avg] Yellow: Uncalibrated · Bane, Drow Ranger: Herald☆1 · Axe: Immortal · \
             Crystal Maiden: #400 · Anti-Mage: #7 · Earthshaker: Unknown · Juggernaut: undefined"
        );
    }
}
