//! Turns a packet's `previously` and `added` sections into events, and rebuilds those
//! sections when Dota leaves them out. Port of `global-event-emitter.ts`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::packet::{get, get_str, is_playing_match, Object};

const PROTO: &str = "__proto__";
const PACKET_META_KEYS: [&str; 4] = ["added", "auth", "previously", "provider"];

/// The event names handlers listen to, plus every parent path worth descending into.
pub struct EventIndex {
    listeners: HashSet<String>,
    known: HashSet<String>,
}

impl EventIndex {
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut listeners = HashSet::new();
        let mut known = HashSet::new();
        for name in names {
            for (end, _) in name.match_indices(':') {
                known.insert(name[..end].to_owned());
            }
            known.insert(name.to_owned());
            listeners.insert(name.to_owned());
        }
        Self { listeners, known }
    }
}

#[derive(Debug, PartialEq)]
pub struct Event<'a> {
    pub name: String,
    pub data: Cow<'a, Value>,
}

impl<'a> Event<'a> {
    pub fn unmarked_kills(kills: &'a Value) -> Self {
        Self { name: "player:kill_list".to_owned(), data: Cow::Borrowed(kills) }
    }
}

/// Events for one section (`previously` or `added`), in the order Dota listed the changes.
pub fn section_events<'a>(packet: &'a Object, section: &str, index: &EventIndex) -> Vec<Event<'a>> {
    let mut events = Vec::new();
    if let Some(changed) = packet.get(section).and_then(Value::as_object) {
        collect("", changed, packet, index, &mut events);
    }
    events
}

fn collect<'a>(
    prefix: &str,
    changed: &Object,
    body: &'a Object,
    index: &EventIndex,
    events: &mut Vec<Event<'a>>,
) {
    for (key, changed_value) in changed {
        if key == PROTO {
            continue;
        }
        let name = format!("{prefix}{key}");
        if !index.known.contains(&name) {
            continue;
        }
        let Some(value) = body.get(key).filter(|value| !value.is_null()) else {
            continue;
        };
        let has_listener = index.listeners.contains(&name);
        let child_prefix = format!("{name}:");
        match (changed_value.as_object(), value.as_object()) {
            (Some(changed_object), Some(body_object)) => {
                if has_listener {
                    let data = Cow::Owned(Value::Object(project(changed_object, body_object)));
                    events.push(Event { name, data });
                }
                collect(&child_prefix, changed_object, body_object, index, events);
            }
            (_, body_object) => {
                if has_listener {
                    events.push(Event { name, data: Cow::Borrowed(value) });
                }
                // The whole object is new, so every child counts as changed.
                for (child, child_value) in body_object.into_iter().flatten() {
                    let child_name = format!("{child_prefix}{child}");
                    if child != PROTO && index.listeners.contains(&child_name) {
                        events.push(Event { name: child_name, data: Cow::Borrowed(child_value) });
                    }
                }
            }
        }
    }
}

/// Current values of the keys that changed.
fn project(changed: &Object, body: &Object) -> Object {
    changed
        .keys()
        .filter(|key| *key != PROTO)
        .filter_map(|key| Some((key.clone(), body.get(key).filter(|v| !v.is_null())?.clone())))
        .collect()
}

#[derive(Debug, Default, PartialEq)]
pub struct Changes {
    pub added: Option<Object>,
    pub previously: Option<Object>,
}

/// After a POST times out, Dota sends full state with no `previously` or `added`. Without
/// them a game end or hero change in that packet would never be noticed.
pub fn fill_missing_changes(before: &Object, packet: &mut Object) {
    if packet.contains_key("previously") || packet.contains_key("added") {
        return;
    }
    let Changes { added, previously } = diff(before, packet, &PACKET_META_KEYS);
    if let Some(added) = added {
        packet.insert("added".to_owned(), Value::Object(added));
    }
    if let Some(previously) = previously {
        packet.insert("previously".to_owned(), Value::Object(previously));
    }
}

/// The sections Dota would have sent for the step from `before` to `after`: old values of
/// changed leaves, `true` for a removed object, and `true` at every leaf of anything new.
pub fn diff(before: &Object, after: &Object, skip: &[&str]) -> Changes {
    let skipped = |key: &String| key == PROTO || skip.contains(&key.as_str());
    let mut changes = Changes::default();
    for (key, now) in after.iter().filter(|(key, _)| !skipped(key)) {
        match (before.get(key), now) {
            (None, _) => set(&mut changes.added, key, mark_added(now)),
            (Some(Value::Object(was)), Value::Object(now)) => {
                let nested = diff(was, now, &[]);
                if let Some(added) = nested.added {
                    set(&mut changes.added, key, Value::Object(added));
                }
                if let Some(previously) = nested.previously {
                    set(&mut changes.previously, key, Value::Object(previously));
                }
            }
            (Some(was), now) if !same(was, now) => {
                set(&mut changes.previously, key, was.clone());
            }
            _ => {}
        }
    }
    for (key, was) in before.iter().filter(|(key, _)| !skipped(key)) {
        if !after.contains_key(key) {
            let was = if was.is_object() { Value::Bool(true) } else { was.clone() };
            set(&mut changes.previously, key, was);
        }
    }
    changes
}

fn set(section: &mut Option<Object>, key: &str, value: Value) {
    section.get_or_insert_with(Map::new).insert(key.to_owned(), value);
}

fn mark_added(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| *key != PROTO)
                .map(|(key, child)| (key.clone(), mark_added(child)))
                .collect(),
        ),
        _ => Value::Bool(true),
    }
}

/// Equality as JavaScript sees it: 1 and 1.0 match, and objects inside arrays match only
/// when their keys are in the same order.
fn same(was: &Value, now: &Value) -> bool {
    match (was, now) {
        (Value::Number(was), Value::Number(now)) => was.as_f64() == now.as_f64(),
        (Value::Array(was), Value::Array(now)) => {
            was.len() == now.len() && was.iter().zip(now).all(|(was, now)| same(was, now))
        }
        (Value::Object(was), Value::Object(now)) => {
            was.len() == now.len()
                && was
                    .iter()
                    .zip(now)
                    .all(|((was_key, was), (key, now))| was_key == key && same(was, now))
        }
        _ => was == now,
    }
}

/// Kill counts from the last packet of one streamer's match.
#[derive(Debug, Default)]
pub struct KillSnapshot {
    /// `None` until the first packet, when there is nothing to compare against.
    match_id: Option<String>,
    counts: HashMap<String, f64>,
}

impl KillSnapshot {
    /// Dota sometimes raises a kill count without listing it as changed. Returns those
    /// increases, or `None` when there are none.
    pub fn unmarked_increases(&mut self, packet: &Object, is_dev: bool) -> Option<Object> {
        if !is_playing_match(packet, true, is_dev) {
            return None;
        }
        let kills = get(packet, &["player", "kill_list"])?.as_object()?;
        let match_id = get_str(packet, &["map", "matchid"]).unwrap_or_default();
        let same_match = self.match_id.as_deref() == Some(match_id);
        let mut counts = HashMap::with_capacity(kills.len());
        let mut increases = None;
        for (key, value) in kills.iter().filter(|(key, _)| *key != PROTO) {
            let Some(count) = value.as_f64() else {
                continue;
            };
            let previous = self.counts.get(key).copied().unwrap_or(0.0);
            if same_match
                && count > previous
                && !has_kill_marker(packet, "previously", key)
                && !has_kill_marker(packet, "added", key)
            {
                set(&mut increases, key, value.clone());
            }
            counts.insert(key.clone(), count);
        }
        *self = Self { match_id: Some(match_id.to_owned()), counts };
        increases
    }
}

fn has_kill_marker(packet: &Object, section: &str, key: &str) -> bool {
    match get(packet, &[section, "player", "kill_list"]) {
        Some(Value::Bool(marked)) => *marked,
        Some(Value::Object(marked)) => marked.contains_key(key),
        _ => false,
    }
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

    fn events(packet: Value, section: &str, names: &[&str]) -> Vec<(String, Value)> {
        section_events(&object(packet), section, &EventIndex::new(names.iter().copied()))
            .into_iter()
            .map(|event| (event.name, event.data.into_owned()))
            .collect()
    }

    #[test]
    fn emits_the_current_value_of_a_changed_leaf() {
        let packet = json!({
            "hero": { "alive": false, "level": 3 },
            "previously": { "hero": { "alive": true, "level": 2 } }
        });
        assert_eq!(
            events(packet, "previously", &["hero:alive"]),
            [("hero:alive".to_owned(), json!(false))]
        );
    }

    #[test]
    fn emits_only_changed_keys_to_an_object_listener() {
        let packet = json!({
            "player": { "kill_list": { "victimid_1": 2, "victimid_2": 1 } },
            "previously": { "player": { "kill_list": { "victimid_1": 1 } } }
        });
        assert_eq!(
            events(packet, "previously", &["player:kill_list"]),
            [("player:kill_list".to_owned(), json!({ "victimid_1": 2 }))]
        );
    }

    #[test]
    fn emits_every_listened_child_of_a_new_object() {
        let packet = json!({
            "map": { "game_state": "PRE_GAME", "paused": null, "name": "start" },
            "added": { "map": true }
        });
        assert_eq!(
            events(packet, "added", &["map:paused", "map:game_state"]),
            [
                ("map:game_state".to_owned(), json!("PRE_GAME")),
                ("map:paused".to_owned(), Value::Null),
            ]
        );
    }

    #[test]
    fn stays_silent_for_removed_values() {
        let packet =
            json!({ "map": {}, "previously": { "map": { "paused": true }, "hero": true } });
        assert!(events(packet, "previously", &["map:paused", "hero:id"]).is_empty());
    }

    #[test]
    fn rebuilds_sections_after_a_lost_packet() {
        let before = object(json!({
            "auth": { "token": "a" },
            "map": { "clock_time": 10, "win_team": "none" },
            "items": { "slot0": { "name": "empty" } },
            "draft": { "pick": 1 }
        }));
        let mut packet = object(json!({
            "auth": { "token": "b" },
            "map": { "clock_time": 10.0, "win_team": "radiant" },
            "items": { "slot0": { "name": "empty" }, "slot1": { "name": "item_tango" } }
        }));
        fill_missing_changes(&before, &mut packet);
        assert_eq!(packet["previously"], json!({ "map": { "win_team": "none" }, "draft": true }));
        assert_eq!(packet["added"], json!({ "items": { "slot1": { "name": true } } }));
    }

    #[test]
    fn keeps_the_sections_dota_sent() {
        let mut packet = object(json!({ "map": { "clock_time": 2 }, "previously": {} }));
        fill_missing_changes(&object(json!({ "map": { "clock_time": 1 } })), &mut packet);
        assert_eq!(packet["previously"], json!({}));
        assert!(!packet.contains_key("added"));
    }

    #[test]
    fn adds_nothing_when_nothing_changed() {
        let before = object(json!({ "map": { "clock_time": 1 }, "wearables": [1, 2] }));
        assert_eq!(diff(&before, &before.clone(), &[]), Changes::default());
    }

    fn kills(match_id: &str, count: u32, previously: Value) -> Object {
        object(json!({
            "map": { "matchid": match_id },
            "player": { "activity": "playing", "kill_list": { "victimid_1": count } },
            "previously": previously
        }))
    }

    #[test]
    fn reports_a_kill_dota_did_not_mark() {
        let mut snapshot = KillSnapshot::default();
        assert_eq!(snapshot.unmarked_increases(&kills("1", 1, json!({})), false), None);
        assert_eq!(
            snapshot.unmarked_increases(&kills("1", 2, json!({})), false),
            Some(object(json!({ "victimid_1": 2 })))
        );
        assert_eq!(snapshot.unmarked_increases(&kills("1", 2, json!({})), false), None);
    }

    #[test]
    fn leaves_marked_kills_and_new_matches_alone() {
        let mut snapshot = KillSnapshot::default();
        snapshot.unmarked_increases(&kills("1", 1, json!({})), false);
        let marked = json!({ "player": { "kill_list": { "victimid_1": 1 } } });
        assert_eq!(snapshot.unmarked_increases(&kills("1", 2, marked), false), None);
        assert_eq!(snapshot.unmarked_increases(&kills("2", 5, json!({})), false), None);
    }

    #[test]
    fn compares_against_nothing_when_the_first_packet_has_no_match_id() {
        let mut snapshot = KillSnapshot::default();
        assert_eq!(snapshot.unmarked_increases(&kills("", 3, json!({})), false), None);
    }
}
