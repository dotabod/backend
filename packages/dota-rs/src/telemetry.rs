//! A line of totals every five minutes, to compare releases and find leaks. Port of
//! `retention-telemetry.ts`. `.github/scripts/compare_resources.py` reads it.

use std::time::Duration;

use serde_json::{json, Value};

use tokio::time::Instant;

use crate::ingress_health::IngressHealth;
use crate::process;

pub const LOG_EVERY: Duration = Duration::from_secs(5 * 60);
pub const MESSAGE: &str = "[DOTA] Retention telemetry";

/// Only totals. User IDs and packets must not end up in the log.
#[derive(Default)]
pub struct Handlers {
    total: usize,
    online: usize,
    live: usize,
    pending: usize,
    fresh: usize,
    stale: usize,
    seen_event_keys: usize,
}

impl Handlers {
    /// Adds a streamer. `live` and `pending` are when those packets arrived, if they are kept.
    pub fn add(
        &mut self,
        online: bool,
        live: Option<Instant>,
        pending: Option<Instant>,
        seen_event_keys: usize,
        health: &IngressHealth,
        now: Instant,
    ) {
        self.total += 1;
        self.online += usize::from(online);
        self.live += usize::from(live.is_some());
        self.pending += usize::from(pending.is_some());
        self.seen_event_keys += seen_event_keys;
        if let Some(newest) = live.max(pending) {
            let fresh = health.is_fresh(newest, now);
            self.fresh += usize::from(fresh);
            self.stale += usize::from(!fresh);
        }
    }
}

/// Sizes of the lists that should not keep growing.
#[derive(Default)]
pub struct Registries {
    pub looking_up: usize,
    pub draft_starts: usize,
    pub game_clips: usize,
}

pub fn report(handlers: &Handlers, registries: &Registries, posts: u64, uptime: Duration) -> Value {
    let memory = process::memory();
    json!({
        "activeResources": { "tcpSockets": process::sockets() },
        "gsiHandlers": {
            "freshHandlers": handlers.fresh,
            "handlersWithoutPackets": handlers.total - handlers.fresh - handlers.stale,
            "livePackets": handlers.live,
            "offline": handlers.total - handlers.online,
            "online": handlers.online,
            "pendingPackets": handlers.pending,
            "seenEventKeys": handlers.seen_event_keys,
            "staleHandlers": handlers.stale,
            "total": handlers.total
        },
        "gsiPosts": posts,
        "matchMaps": {
            "draftStart": registries.draft_starts,
            "gameInProgressClip": registries.game_clips
        },
        // There is no garbage-collected heap. Memory without a file behind it comes closest.
        "memory": { "heapUsedBytes": memory.anonymous, "rssBytes": memory.resident },
        "processCpuMicros": process::cpu_micros(),
        "registries": { "lookingUpToken": registries.looking_up },
        "uptimeSeconds": uptime.as_secs_f64()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_streamers_by_their_newest_packet() {
        let start = Instant::now();
        let now = start + Duration::from_secs(100);
        let recent = Some(now - Duration::from_secs(1));
        let health = IngressHealth::new(start);
        let mut handlers = Handlers::default();
        handlers.add(true, recent, None, 20, &health, now);
        handlers.add(false, Some(start), recent, 3, &health, now);
        handlers.add(false, None, Some(start), 0, &health, now);
        handlers.add(false, None, None, 0, &health, now);
        let registries = Registries { looking_up: 7, draft_starts: 4, game_clips: 5 };
        let report = report(&handlers, &registries, 555, Duration::from_millis(123_500));
        let expected = json!({
            "freshHandlers": 2, "handlersWithoutPackets": 1, "livePackets": 2, "offline": 3,
            "online": 1, "pendingPackets": 2, "seenEventKeys": 23, "staleHandlers": 1, "total": 4
        });
        assert_eq!(report["gsiHandlers"], expected);
        assert_eq!((&report["gsiPosts"], &report["uptimeSeconds"]), (&json!(555), &json!(123.5)));
        // The comparison script accepts whole numbers only.
        for number in [&report["processCpuMicros"], &report["memory"]["heapUsedBytes"]] {
            assert!(number.is_u64());
        }
        assert!(report["memory"]["rssBytes"].as_u64().unwrap() > 0);
    }
}
