//! One streamer's packets: the live one, the one held while offline, and the last one
//! compared against.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use tokio::time::Instant;

use crate::changes::{fill_missing_changes, section_events, Event, EventIndex, KillSnapshot};
use crate::packet::{get, get_str, is_playing_match, Object};

/// Dota's own throttle and heartbeat keep packets seconds apart. Anything older belongs to
/// another session, so comparing against it would invent changes.
const MAX_BASELINE_AGE: Duration = Duration::from_secs(60);
/// Two missed 30 second heartbeats plus jitter.
pub const STALE_AFTER: Duration = Duration::from_secs(75);

/// Dota sends something at least every 30 seconds, plus jitter. After this the match may be gone.
pub const FOLLOW_MATCH_FOR: Duration = Duration::from_secs(45);

struct Received {
    packet: Arc<Object>,
    at: Instant,
}

#[derive(Default)]
pub struct Session {
    online: bool,
    current: Option<Received>,
    pending: Option<Received>,
    baseline: Option<Received>,
    kills: KillSnapshot,
}

/// A packet to act on, with the kills Dota did not mark in it.
pub struct Tick {
    pub packet: Arc<Object>,
    unmarked_kills: Option<Value>,
}

impl Session {
    pub fn new(online: bool) -> Self {
        Self { online, ..Self::default() }
    }

    pub fn current(&self) -> Option<&Arc<Object>> {
        self.current.as_ref().map(|received| &received.packet)
    }

    /// When the current packet arrived.
    pub fn received_at(&self) -> Option<Instant> {
        self.current.as_ref().map(|received| received.at)
    }

    /// When the packet held for the next stream arrived.
    pub fn pending_since(&self) -> Option<Instant> {
        self.pending.as_ref().map(|received| received.at)
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn is_online(&self) -> bool {
        self.online
    }

    /// Whether a packet comes from another PC than the match that is followed. Streamers use one
    /// token on all their PCs, and two games that take turns would each reset the other's match.
    pub fn is_from_another_game(&self, packet: &Object, now: Instant, is_dev: bool) -> bool {
        let Some(Received { packet: current, at }) = &self.current else {
            return false;
        };
        const STEAM_ID: [&str; 2] = ["player", "steamid"];
        let Some(followed) = get_str(current, &STEAM_ID).filter(|id| !id.is_empty()) else {
            return false;
        };
        // Without a player, the packet that leaves a match still lists the account it had before.
        let sender = get_str(packet, &STEAM_ID)
            .or_else(|| get_str(packet, &["previously", "player", "steamid"]));
        let is_match = get_str(current, &["map", "matchid"])
            .is_some_and(|id| id.parse::<u64>().is_ok_and(|id| id > 0));
        let is_over = get(current, &["map", "win_team"]).is_some_and(|team| team != "none");
        sender != Some(followed)
            && is_match
            && !is_over
            && is_playing_match(current, true, is_dev)
            && now.duration_since(*at) <= FOLLOW_MATCH_FOR
    }

    /// `None` while the stream is offline. The packet is kept for when it starts.
    pub fn receive(&mut self, mut packet: Object, now: Instant, is_dev: bool) -> Option<Tick> {
        if !self.online {
            self.pending = Some(Received { packet: Arc::new(packet), at: now });
            return None;
        }
        if let Some(before) = &self.baseline {
            if now.duration_since(before.at) <= MAX_BASELINE_AGE {
                fill_missing_changes(&before.packet, &mut packet);
            }
        }
        let unmarked_kills = self.kills.unmarked_increases(&packet, is_dev).map(Value::Object);
        let packet = Arc::new(packet);
        self.pending = None;
        self.current = Some(Received { packet: Arc::clone(&packet), at: now });
        self.baseline = Some(Received { packet: Arc::clone(&packet), at: now });
        Some(Tick { packet, unmarked_kills })
    }

    pub fn set_online(&mut self, online: bool, now: Instant) {
        if self.online == online {
            return;
        }
        self.online = online;
        if !online {
            self.current = None;
            return;
        }
        self.expire(now);
        if let Some(pending) = self.pending.take() {
            self.current = Some(pending);
        }
    }

    /// Frees packets that are too old to use, even if no further packet arrives.
    pub fn expire(&mut self, now: Instant) {
        let too_old = |received: &mut Received, limit| now.duration_since(received.at) > limit;
        self.pending.take_if(|received| too_old(received, STALE_AFTER));
        self.baseline.take_if(|received| too_old(received, MAX_BASELINE_AGE));
    }
}

impl Tick {
    pub fn events(&self, index: &EventIndex) -> Vec<Event<'_>> {
        let mut events = section_events(&self.packet, "previously", index);
        events.extend(section_events(&self.packet, "added", index));
        events.extend(self.unmarked_kills.as_ref().map(Event::unmarked_kills));
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn playing(state: &str, winner: &str) -> Object {
        let packet = json!({
            "map": { "customgamename": "", "game_state": state, "matchid": "1", "win_team": winner },
            "player": { "activity": "playing", "team_name": "radiant" }
        });
        packet.as_object().expect("an object").clone()
    }

    fn names(tick: &Tick) -> Vec<String> {
        let index = EventIndex::new(["map:game_state", "map:win_team"]);
        tick.events(&index).into_iter().map(|event| event.name).collect()
    }

    #[test]
    fn notices_a_game_end_sent_without_changes() {
        let start = Instant::now();
        let mut session = Session::new(true);
        let first = session.receive(playing("IN_PROGRESS", "none"), start, false).unwrap();
        assert!(names(&first).is_empty());
        let later = start + Duration::from_secs(60);
        let last = session.receive(playing("POST_GAME", "radiant"), later, false).unwrap();
        assert_eq!(names(&last), ["map:game_state", "map:win_team"]);
    }

    #[test]
    fn does_not_compare_across_sessions() {
        let start = Instant::now();
        let mut session = Session::new(true);
        session.receive(playing("IN_PROGRESS", "none"), start, false);
        let later = start + Duration::from_secs(61);
        let last = session.receive(playing("POST_GAME", "radiant"), later, false).unwrap();
        assert!(names(&last).is_empty());
    }

    #[test]
    fn restores_the_held_packet_when_the_stream_starts() {
        let start = Instant::now();
        let mut session = Session::new(false);
        assert!(session.receive(playing("PRE_GAME", "none"), start, false).is_none());
        assert!(session.current().is_none());
        session.set_online(true, start + STALE_AFTER);
        assert_eq!(session.current().unwrap()["map"]["game_state"], "PRE_GAME");
        assert!(!session.has_pending());
    }

    #[test]
    fn drops_a_held_packet_that_is_too_old() {
        let start = Instant::now();
        let mut session = Session::new(false);
        session.receive(playing("PRE_GAME", "none"), start, false);
        session.set_online(true, start + STALE_AFTER + Duration::from_millis(1));
        assert!(session.current().is_none());
    }

    #[test]
    fn follows_one_of_two_games() {
        let game = |account: &str, winner: &str| {
            let mut packet = playing("IN_PROGRESS", winner);
            packet["player"]["steamid"] = json!(account);
            packet
        };
        let leaving = |account: &str| {
            let packet = json!({ "previously": { "player": { "steamid": account } } });
            packet.as_object().expect("an object").clone()
        };
        let start = Instant::now();
        let is_other = |followed: Object, packet: &Object, seconds: u64| {
            let mut session = Session::new(true);
            session.receive(followed, start, false);
            session.is_from_another_game(packet, start + Duration::from_secs(seconds), false)
        };
        let running = || game("main", "none");
        for other in [game("smurf", "none"), leaving("smurf"), Object::new()] {
            assert!(is_other(running(), &other, 45), "{other:?}");
            assert!(!is_other(running(), &other, 46), "its PC is silent");
            assert!(!is_other(game("main", "radiant"), &other, 0), "the match is over");
            assert!(!is_other(leaving("main"), &other, 0), "nothing to follow");
        }
        for own in [game("main", "none"), leaving("main")] {
            assert!(!is_other(running(), &own, 0), "{own:?}");
        }
        let mut bots = running();
        bots["map"]["matchid"] = json!("0");
        assert!(!is_other(bots, &game("smurf", "none"), 0));
    }

    #[test]
    fn clears_the_live_packet_when_the_stream_ends() {
        let start = Instant::now();
        let mut session = Session::new(true);
        session.receive(playing("PRE_GAME", "none"), start, false);
        session.set_online(false, start);
        assert!(session.current().is_none());
    }
}
