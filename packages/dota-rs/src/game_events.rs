//! Picks the in-game events not seen before. Port of `select-new-events.ts`.

use std::collections::HashSet;

use serde_json::Value;

/// Dota repeats recent events in every packet, but may list a one-off event in only one. Each
/// live packet has to pass through here. Returns unseen events, oldest first.
pub fn select_new<'a>(seen: &mut HashSet<String>, events: &'a [Value]) -> Vec<&'a Value> {
    // Record keys after filtering, so two events with one key in a single packet both count.
    let mut fresh: Vec<_> = events.iter().filter(|event| !seen.contains(&key(event))).collect();
    seen.extend(fresh.iter().map(|event| key(event)));
    // Dota lists the newest first, including within the same second.
    fresh.reverse();
    fresh.sort_by(|a, b| game_time(a).total_cmp(&game_time(b)));
    fresh
}

fn game_time(event: &Value) -> f64 {
    event["game_time"].as_f64().unwrap_or_default()
}

/// The clock stops during a pause, so chat also needs its speaker and text.
fn key(event: &Value) -> String {
    let base = format!("{}-{}", event["game_time"], event["event_type"]);
    if event["event_type"] == "chat_message" {
        return format!("{base}-{}-{}", event["player_id"], event["message"]);
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chat(time: u32, message: &str) -> Value {
        json!({ "event_type": "chat_message", "game_time": time, "message": message, "player_id": 1 })
    }

    #[test]
    fn returns_unseen_events_oldest_first() {
        let events = [chat(9, "c"), chat(5, "b"), chat(5, "a")];
        let mut seen = HashSet::new();
        let messages: Vec<_> =
            select_new(&mut seen, &events).iter().map(|event| event["message"].clone()).collect();
        assert_eq!(messages, ["a", "b", "c"]);
        assert!(select_new(&mut seen, &events).is_empty());
    }

    #[test]
    fn keeps_two_identical_events_from_one_packet() {
        let tip = json!({ "event_type": "tip", "game_time": 3 });
        let events = [tip.clone(), tip];
        let mut seen = HashSet::new();
        assert_eq!(select_new(&mut seen, &events).len(), 2);
        assert!(select_new(&mut seen, &events).is_empty());
    }
}
