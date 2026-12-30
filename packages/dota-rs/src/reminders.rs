//! The timed chat reminders checked on every live packet. Port of `check-midas.ts`,
//! `check-passive-tp.ts`, `check-tread-toggle.ts` and `neutral-item-timer.ts`.
//!
//! Times are Unix milliseconds because the state is stored in Redis across restarts.

use serde_json::Value;

use crate::packet::{get, Object};

const MIDAS_IDLE_MS: i64 = 10_000;
const NO_SCROLL_MS: i64 = 30_000;
const TREADS_MANA: f64 = 120.0;

/// Items matching `names` in the inventory, or also the backpack.
pub fn find_items<'a>(packet: &'a Object, names: &[&str], backpack: bool) -> Vec<&'a Value> {
    let Some(items) = get(packet, &["items"]).and_then(Value::as_object) else {
        return Vec::new();
    };
    // Always 17 slots during a match.
    if items.len() != 17 {
        return Vec::new();
    }
    items
        .values()
        .take(if backpack { 9 } else { 6 })
        .filter(|item| item["name"].as_str().is_some_and(|name| names.contains(&name)))
        .collect()
}

/// When something was first left idle, and when chat was told. Zero means not yet.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Idle {
    pub since: i64,
    pub told: i64,
}

#[derive(Debug, PartialEq)]
pub enum Notice {
    Idle,
    /// Used or found again after this many seconds.
    Resolved(i64),
}

impl Idle {
    /// Hand of Midas holds two charges, so two means it is not being used.
    pub fn midas(&mut self, charges: Option<f64>, now: i64) -> Option<Notice> {
        self.update(charges == Some(2.0), MIDAS_IDLE_MS, now)
    }

    pub fn scroll(&mut self, has_scroll: bool, now: i64) -> Option<Notice> {
        self.update(!has_scroll, NO_SCROLL_MS, now)
    }

    fn update(&mut self, idle: bool, limit: i64, now: i64) -> Option<Notice> {
        if !idle {
            let told = std::mem::take(self).told;
            return (told != 0).then(|| Notice::Resolved((now - told + limit + 500) / 1000));
        }
        if self.told != 0 {
            return None;
        }
        if self.since == 0 {
            self.since = now;
        } else if now - self.since > limit {
            self.told = now;
            return Some(Notice::Idle);
        }
        None
    }
}

pub fn has_scroll(packet: &Object) -> bool {
    get(packet, &["items", "teleport0"]).is_some_and(|scroll| scroll["name"] != "empty")
}

/// Mana saved by switching Power Treads.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Treads {
    pub mana_at_last_toggle: f64,
    pub mana_saved: f64,
    pub toggles: u32,
}

impl Treads {
    /// Returns whether this packet was a toggle. The caller checks for the item and setting.
    pub fn update(&mut self, packet: &Object) -> bool {
        let number = |path: &[&str]| get(packet, path).and_then(Value::as_f64);
        let (Some(mana), Some(max)) = (number(&["hero", "mana"]), number(&["hero", "max_mana"]))
        else {
            return false;
        };
        let change = max - number(&["previously", "hero", "max_mana"]).unwrap_or_default();
        if mana == 0.0 || max == 0.0 || change.abs() != TREADS_MANA {
            return false;
        }
        if change > 0.0 {
            self.mana_at_last_toggle = mana;
            return true;
        }
        let saved = self.mana_at_last_toggle - mana - TREADS_MANA;
        if saved > 0.0 {
            self.toggles += 1;
            self.mana_saved += saved;
        }
        true
    }
}

/// Seconds until each neutral item tier. Turbo takes half as long.
const TIER_SECONDS: [f64; 5] = [0.0, 900.0, 1500.0, 2100.0, 3600.0];
const TIER_WINDOW: f64 = 3.0;

#[derive(Debug, Default)]
pub struct NeutralItems {
    last_checked: f64,
    announced: [bool; TIER_SECONDS.len()],
}

impl NeutralItems {
    /// Whether a tier may have just unlocked. Only then is the game mode worth looking up.
    pub fn is_due(&mut self, packet: &Object) -> bool {
        let number = |key| get(packet, &["map", key]).and_then(Value::as_f64);
        let Some(clock) = number("clock_time") else {
            return false;
        };
        if number("game_time").unwrap_or_default() == 0.0 || clock - self.last_checked < 1.0 {
            return false;
        }
        self.last_checked = clock;
        TIER_SECONDS.iter().any(|at| unlocked(clock, *at) || unlocked(clock, at / 2.0))
    }

    /// Tiers to announce now, counted from 1.
    pub fn take(&mut self, clock: f64, turbo: bool) -> Vec<usize> {
        let mut tiers = Vec::new();
        for (index, at) in TIER_SECONDS.iter().enumerate() {
            let at = if turbo { at / 2.0 } else { *at };
            if unlocked(clock, at) && !self.announced[index] {
                self.announced[index] = true;
                tiers.push(index + 1);
            }
        }
        tiers
    }

    pub fn reset(&mut self) {
        *self = Self { last_checked: -1.0, ..Self::default() };
    }
}

fn unlocked(clock: f64, at: f64) -> bool {
    (0.0..=TIER_WINDOW).contains(&(clock - at))
}

/// Which message to use once a scroll is back.
pub fn scroll_message(packet: &Object) -> &'static str {
    match get(packet, &["hero", "alive"]) {
        Some(Value::Bool(false)) => "chatters.tpFromDeath",
        _ => "chatters.tpFound",
    }
}

/// Missing scrolls are normal in the first 30 seconds. A packet without a clock still counts.
pub fn is_past_opening(packet: &Object) -> bool {
    get(packet, &["map", "clock_time"])
        .is_none_or(|clock| clock.as_f64().is_some_and(|clock| clock > 30.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Object {
        value.as_object().expect("an object").clone()
    }

    fn inventory(slot: usize, name: &str) -> Object {
        let mut items = Object::new();
        for i in 0..17 {
            let name = if i == slot { name } else { "empty" };
            items.insert(format!("slot{i}"), json!({ "name": name }));
        }
        object(json!({ "items": items }))
    }

    #[test]
    fn searches_the_backpack_only_when_asked() {
        let packet = inventory(7, "item_hand_of_midas");
        assert!(find_items(&packet, &["item_hand_of_midas"], false).is_empty());
        assert_eq!(find_items(&packet, &["item_hand_of_midas"], true).len(), 1);
        assert!(find_items(&packet, &["item_cheese"], true).is_empty());
        let partial = object(json!({ "items": { "slot0": { "name": "item_cheese" } } }));
        assert!(find_items(&partial, &["item_cheese"], true).is_empty());
    }

    #[test]
    fn reports_an_idle_midas_once_and_then_its_use() {
        let mut idle = Idle::default();
        assert_eq!(idle.midas(Some(2.0), 1000), None);
        assert_eq!(idle.midas(Some(2.0), 11_000), None);
        assert_eq!(idle.midas(Some(2.0), 11_001), Some(Notice::Idle));
        assert_eq!(idle.midas(Some(2.0), 60_000), None);
        assert_eq!(idle.midas(Some(1.0), 16_001), Some(Notice::Resolved(15)));
        assert_eq!(idle, Idle::default());
    }

    #[test]
    fn forgets_a_scroll_that_came_back_in_time() {
        let mut idle = Idle::default();
        idle.scroll(false, 1000);
        assert_eq!(idle.scroll(true, 20_000), None);
        idle.scroll(false, 21_000);
        assert_eq!(idle.scroll(false, 51_000), None);
        assert_eq!(idle.scroll(false, 51_001), Some(Notice::Idle));
    }

    #[test]
    fn waits_for_the_opening_to_pass() {
        let at = |clock: i32| object(json!({ "map": { "clock_time": clock } }));
        assert!(!is_past_opening(&at(30)));
        assert!(is_past_opening(&at(31)));
        assert!(is_past_opening(&Object::new()));
    }

    #[test]
    fn counts_mana_saved_by_a_full_toggle() {
        let packet = |mana: u32, max: u32, before: u32| {
            object(json!({
                "hero": { "mana": mana, "max_mana": max },
                "previously": { "hero": { "max_mana": before } }
            }))
        };
        let mut treads = Treads::default();
        assert!(treads.update(&packet(500, 1120, 1000)));
        assert!(!treads.update(&packet(400, 1120, 1120)));
        assert!(treads.update(&packet(300, 1000, 1120)));
        assert_eq!((treads.toggles, treads.mana_saved), (1, 80.0));
    }

    #[test]
    fn announces_each_neutral_tier_once() {
        let at = |clock: u32| object(json!({ "map": { "clock_time": clock, "game_time": 1 } }));
        let mut items = NeutralItems::default();
        assert!(!items.is_due(&at(890)));
        assert!(items.is_due(&at(901)));
        assert!(!items.is_due(&at(901)));
        assert_eq!(items.take(901.0, false), [2]);
        assert!(items.take(902.0, false).is_empty());
        assert_eq!(NeutralItems::default().take(450.0, true), [2]);
        items.reset();
        assert_eq!(items.take(902.0, false), [2]);
    }
}
