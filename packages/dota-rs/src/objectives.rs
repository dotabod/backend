//! Roshan and Aegis timers. Port of `event.roshan_killed.ts`, `event.aegis_picked_up.ts`,
//! `rosh-res.ts` and their helpers.
//!
//! The JSON is what Node stores in Redis and sends to the overlay, so either version can
//! carry on with a match the other one started.

use dotabod_common::i18n::I18n;
use jiff::Timestamp;
use serde_json::{json, Value};

use crate::packet::{get, Object};
use crate::roster::Roster;

const ROSHAN_MIN_SECONDS: f64 = 8.0 * 60.0;
const ROSHAN_MAX_SECONDS: f64 = 11.0 * 60.0;
const AEGIS_SECONDS: f64 = 5.0 * 60.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Roshan {
    pub count: u64,
    pub min_seconds: f64,
    /// Seconds after `min_seconds` once refreshed, as the overlay expects.
    pub max_seconds: f64,
    min_time: String,
    max_time: String,
    min_at: i64,
    max_at: i64,
}

impl Roshan {
    /// `now` is in Unix milliseconds.
    pub fn killed(packet: &Object, event: &Value, kills: u64, turbo: bool, now: i64) -> Self {
        let speed = if turbo { 2.0 } else { 1.0 };
        let since = seconds_since(packet, event);
        let min_seconds = (ROSHAN_MIN_SECONDS - since) / speed;
        let max_seconds = (ROSHAN_MAX_SECONDS - since) / speed;
        let clock = map_number(packet, "clock_time").unwrap_or_default();
        Self {
            count: kills + 1,
            min_seconds,
            max_seconds,
            min_time: clock_text(clock + min_seconds),
            max_time: clock_text(clock + max_seconds),
            min_at: later(now, min_seconds),
            max_at: later(now, max_seconds),
        }
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            count: value["count"].as_u64()?,
            min_seconds: value["minS"].as_f64()?,
            max_seconds: value["maxS"].as_f64()?,
            min_time: value["minTime"].as_str()?.to_owned(),
            max_time: value["maxTime"].as_str()?.to_owned(),
            min_at: read_date(&value["minDate"])?,
            max_at: read_date(&value["maxDate"])?,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "count": self.count,
            "maxDate": date(self.max_at),
            "maxS": self.max_seconds,
            "maxTime": self.max_time,
            "minDate": date(self.min_at),
            "minS": self.min_seconds,
            "minTime": self.min_time,
        })
    }

    /// Recalculates the remaining seconds.
    pub fn refresh(&mut self, now: i64) {
        self.min_seconds = seconds_until(self.min_at, now);
        self.max_seconds = match seconds_until(self.max_at, now) {
            0.0 => 0.0,
            seconds => seconds - self.min_seconds,
        };
    }

    /// Call `refresh` first.
    pub fn message(&self, i18n: &I18n, locale: &str) -> String {
        let key = match self.count {
            1..=3 => format!("roshanCount.{}", self.count),
            _ => "roshanCount.more".to_owned(),
        };
        let count = i18n.t(locale, &key, &json!({ "count": self.count }));
        if self.max_seconds <= 0.0 {
            return count;
        }
        let window = json!({ "max": self.max_time, "min": self.min_time });
        format!("{} · {count}", i18n.t(locale, "roshanKilled", &window))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Aegis {
    pub seconds: f64,
    pub hero: Option<String>,
    /// The holder's place in the roster.
    pub player_id: usize,
    pub snatched: bool,
    expire_time: String,
    expire_at: i64,
    /// Missing in records from older versions, which then just run out.
    event_player_id: Option<usize>,
    kills_at_pickup: Option<f64>,
}

impl Aegis {
    pub fn picked_up(
        packet: &Object,
        event: &Value,
        roster: &Roster,
        high_mmr: bool,
        now: i64,
    ) -> Option<Self> {
        let holder = usize::try_from(event["player_id"].as_u64()?).ok()?;
        let seconds = AEGIS_SECONDS - seconds_since(packet, event);
        let clock = map_number(packet, "clock_time").unwrap_or_default();
        let kills = get(packet, &["player", "kill_list", &victim(holder)]);
        Some(Self {
            seconds,
            hero: roster.event_hero(holder, high_mmr).map(str::to_owned),
            player_id: roster.event_index(holder),
            snatched: event["snatched"] == true,
            expire_time: clock_text(clock + seconds),
            expire_at: later(now, seconds),
            event_player_id: Some(holder),
            kills_at_pickup: Some(kills.and_then(Value::as_f64).unwrap_or_default()),
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let index = |key: &str| usize::try_from(value[key].as_u64()?).ok();
        Some(Self {
            seconds: value["expireS"].as_f64()?,
            hero: value["heroName"].as_str().map(str::to_owned),
            player_id: index("playerId")?,
            snatched: value["snatched"] == true,
            expire_time: value["expireTime"].as_str()?.to_owned(),
            expire_at: read_date(&value["expireDate"])?,
            event_player_id: index("eventPlayerId"),
            kills_at_pickup: value["holderKillCountAtPickup"].as_f64(),
        })
    }

    pub fn to_json(&self) -> Value {
        let mut value = self.overlay_json();
        value["eventPlayerId"] = json!(self.event_player_id);
        value["holderKillCountAtPickup"] = json!(self.kills_at_pickup);
        value
    }

    pub fn overlay_json(&self) -> Value {
        json!({
            "expireDate": date(self.expire_at),
            "expireS": self.seconds,
            "expireTime": self.expire_time,
            "heroName": self.hero,
            "playerId": self.player_id,
            "snatched": self.snatched,
        })
    }

    pub fn refresh(&mut self, now: i64) {
        self.seconds = seconds_until(self.expire_at, now);
    }

    /// Whether the streamer has killed the holder since the pickup.
    pub fn holder_was_killed(&self, kills: &Value) -> bool {
        let (Some(holder), Some(before)) = (self.event_player_id, self.kills_at_pickup) else {
            return false;
        };
        kills[victim(holder)].as_f64().unwrap_or_default() > before
    }

    /// Call `refresh` first.
    pub fn message(&self, i18n: &I18n, locale: &str) -> String {
        let (key, emote) = if self.seconds <= 0.0 {
            ("expired", ":)")
        } else if self.snatched {
            ("snatched", "PepeLaugh")
        } else {
            ("pickup", "")
        };
        match self.hero.as_deref().filter(|hero| !hero.is_empty()) {
            Some(hero) => {
                let options = json!({ "emote": emote, "heroName": hero });
                i18n.t(locale, &format!("aegis.{key}"), &options)
            }
            None => i18n.t(locale, &format!("aegis.{key}Unknown"), &json!({ "emote": emote })),
        }
    }
}

fn victim(player_id: usize) -> String {
    format!("victimid_{player_id}")
}

fn map_number(packet: &Object, key: &str) -> Option<f64> {
    get(packet, &["map", key]).and_then(Value::as_f64)
}

/// More than zero when the streamer reconnects after the event.
fn seconds_since(packet: &Object, event: &Value) -> f64 {
    let at = event["game_time"].as_f64().unwrap_or_default();
    map_number(packet, "game_time").map_or(0.0, |now| now - at)
}

fn later(now: i64, seconds: f64) -> i64 {
    now + (seconds * 1000.0) as i64
}

fn seconds_until(at: i64, now: i64) -> f64 {
    (at - now).div_euclid(1000).max(0) as f64
}

/// MM:SS.
fn clock_text(seconds: f64) -> String {
    // Adding zero turns -0 into 0.
    let (minutes, rest) = ((seconds / 60.0).floor() + 0.0, seconds % 60.0 + 0.0);
    format!("{:0>2}:{:0>2}", minutes.to_string(), rest.to_string())
}

/// The format JavaScript uses for dates in JSON.
fn date(millis: i64) -> String {
    let at = Timestamp::from_millisecond(millis).unwrap_or(Timestamp::UNIX_EPOCH);
    at.strftime("%Y-%m-%dT%H:%M:%S.%3fZ").to_string()
}

fn read_date(value: &Value) -> Option<i64> {
    Some(value.as_str()?.parse::<Timestamp>().ok()?.as_millisecond())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roster::Player;

    const NOW: i64 = 1_798_623_566_705;

    fn packet(game_time: u32, clock: u32) -> Object {
        let packet = json!({
            "map": { "clock_time": clock, "game_time": game_time },
            "player": { "kill_list": { "victimid_8": 2 } }
        });
        packet.as_object().expect("an object").clone()
    }

    fn i18n() -> I18n {
        let resources = json!({ "en": {
            "aegis": {
                "expiredUnknown": "expired",
                "pickup": "{{- heroName}} picked up",
                "pickupUnknown": "picked up",
                "snatched": "{{- heroName}} snatched {{emote}}"
            },
            "roshanCount": { "1": "first", "more": "{{count}} kills" },
            "roshanKilled": "{{min}} to {{max}}"
        } });
        I18n::new(resources.as_object().expect("an object"))
    }

    #[test]
    fn times_roshan_from_the_kill() {
        let event = json!({ "game_time": 600 });
        let mut roshan = Roshan::killed(&packet(610, 520), &event, 0, false, NOW);
        assert_eq!((roshan.min_seconds, roshan.max_seconds), (470.0, 650.0));
        assert_eq!(roshan.to_json()["minTime"], "16:30");
        roshan.refresh(NOW + 1);
        assert_eq!((roshan.min_seconds, roshan.max_seconds), (469.0, 180.0));
        assert_eq!(roshan.message(&i18n(), "en"), "16:30 to 19:30 · first");
        roshan.refresh(NOW + 700_000);
        assert_eq!(roshan.message(&i18n(), "en"), "first");
    }

    #[test]
    fn halves_the_wait_in_turbo() {
        let event = json!({ "game_time": 600 });
        let roshan = Roshan::killed(&packet(600, 510), &event, 3, true, NOW);
        assert_eq!((roshan.min_seconds, roshan.max_seconds), (240.0, 330.0));
        assert!(roshan.message(&i18n(), "en").ends_with("4 kills"));
    }

    #[test]
    fn reads_back_what_node_stores() {
        let event = json!({ "game_time": 600 });
        let roshan = Roshan::killed(&packet(600, 510), &event, 0, false, NOW);
        assert_eq!(roshan.to_json()["minDate"], "2026-12-30T09:47:26.705Z");
        assert_eq!(Roshan::from_json(&roshan.to_json()), Some(roshan));

        let pickup = json!({ "game_time": 600, "player_id": 8 });
        let aegis =
            Aegis::picked_up(&packet(600, 510), &pickup, &Roster::default(), false, NOW).unwrap();
        assert_eq!(Aegis::from_json(&aegis.to_json()), Some(aegis));
    }

    #[test]
    fn keeps_the_event_player_apart_from_the_roster_place() {
        let player = |slot, hero_id| Player { slot, hero_id, ..Player::default() };
        let roster = Roster {
            players: vec![player(Some(0), Some(1)), player(Some(8), Some(5))],
            ..Roster::default()
        };
        let pickup = json!({ "game_time": 600, "player_id": 8, "snatched": true });
        let aegis = Aegis::picked_up(&packet(600, 510), &pickup, &roster, true, NOW).unwrap();
        assert_eq!(aegis.player_id, 1);
        assert_eq!(aegis.message(&i18n(), "en"), "Crystal Maiden snatched PepeLaugh");
        assert!(aegis.overlay_json().get("eventPlayerId").is_none());
        assert!(!aegis.holder_was_killed(&json!({ "victimid_8": 2, "victimid_1": 9 })));
        assert!(aegis.holder_was_killed(&json!({ "victimid_8": 3 })));
    }

    #[test]
    fn does_not_guess_the_holder_at_high_mmr() {
        let pickup = json!({ "game_time": 600, "player_id": 8 });
        let picked_up = |high_mmr| {
            Aegis::picked_up(&packet(600, 510), &pickup, &Roster::default(), high_mmr, NOW).unwrap()
        };
        assert_eq!(picked_up(false).message(&i18n(), "en"), "Green picked up");
        let mut unknown = picked_up(true);
        assert_eq!(unknown.message(&i18n(), "en"), "picked up");
        unknown.refresh(NOW + 300_000);
        assert_eq!(unknown.message(&i18n(), "en"), "expired");
    }

    #[test]
    fn leaves_old_records_to_run_out() {
        let old = json!({
            "expireDate": "2026-12-30T09:44:26.705Z", "expireS": 300, "expireTime": "13:30",
            "heroName": "Pudge", "playerId": 2, "snatched": false
        });
        let aegis = Aegis::from_json(&old).unwrap();
        assert!(!aegis.holder_was_killed(&json!({ "victimid_2": 1 })));
    }
}
