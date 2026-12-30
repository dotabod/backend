//! Notices when packets stop arriving from everyone at once. Port of `gsi-ingress-health.ts`.
//!
//! All packets come through one Cloudflare tunnel. When it drops, every streamer seems to close
//! Dota. Freshness checks skip that time, so an outage cannot clear overlays or chat commands in
//! the middle of a match.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dotabod_common::log;
use serde_json::json;

use tokio::time::Instant;

use crate::session::STALE_AFTER;

/// Below this rate an outage looks the same as a quiet hour.
const MIN_USUAL_RATE: f64 = 20.0;
/// A second with less than this share of the usual traffic is outage time.
const DEGRADED_SHARE: f64 = 0.5;
/// Averages roughly the last minute.
const SAMPLE_WEIGHT: f64 = 1.0 / 60.0;
/// Seconds of normal traffic needed before the usual rate is trusted, such as after a deployment.
const WARMUP_SAMPLES: u32 = 60;
/// Clients that post in step right after a deployment cause dips of a second or two.
const MIN_OUTAGE: Duration = Duration::from_secs(5);
/// A longer outage becomes the new usual rate, so a broken tunnel cannot keep an old game alive.
const MAX_EXCUSED: Duration = Duration::from_secs(10 * 60);

struct Outage {
    start: Instant,
    end: Instant,
}

struct Traffic {
    outages: VecDeque<Outage>,
    /// Whether the newest outage is still going on.
    is_down: bool,
    low_since: Option<Instant>,
    sampled_at: Instant,
    sampled_posts: u64,
    usual_rate: f64,
    healthy_samples: u32,
}

pub struct IngressHealth {
    posts: AtomicU64,
    traffic: Mutex<Traffic>,
}

impl IngressHealth {
    pub fn new(now: Instant) -> Self {
        Self {
            posts: AtomicU64::new(0),
            traffic: Mutex::new(Traffic {
                outages: VecDeque::new(),
                is_down: false,
                low_since: None,
                sampled_at: now,
                sampled_posts: 0,
                usual_rate: 0.0,
                healthy_samples: 0,
            }),
        }
    }

    /// Counts a packet. Bad tokens count too, because they came through the tunnel.
    pub fn record(&self) {
        self.posts.fetch_add(1, Ordering::Relaxed);
    }

    pub fn total_posts(&self) -> u64 {
        self.posts.load(Ordering::Relaxed)
    }

    /// Call once a second.
    pub fn sample(&self, now: Instant) {
        self.traffic().sample(self.total_posts(), now);
    }

    /// Whether a packet received at `received` still describes the game.
    pub fn is_fresh(&self, received: Instant, now: Instant) -> bool {
        let age = now.saturating_duration_since(received);
        age <= STALE_AFTER || age - self.downtime(received, now) <= STALE_AFTER
    }

    /// How long packets could not arrive between two times, ten minutes at most.
    fn downtime(&self, from: Instant, to: Instant) -> Duration {
        let traffic = self.traffic();
        let overlaps = traffic
            .outages
            .iter()
            .map(|outage| outage.end.min(to).saturating_duration_since(outage.start.max(from)));
        overlaps.sum::<Duration>().min(MAX_EXCUSED)
    }

    fn traffic(&self) -> MutexGuard<'_, Traffic> {
        self.traffic.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Traffic {
    fn sample(&mut self, posts: u64, now: Instant) {
        let elapsed = now.saturating_duration_since(self.sampled_at);
        if elapsed.is_zero() {
            return;
        }
        let rate = (posts - self.sampled_posts) as f64 / elapsed.as_secs_f64();
        let knows_usual_rate =
            self.healthy_samples >= WARMUP_SAMPLES && self.usual_rate >= MIN_USUAL_RATE;
        if knows_usual_rate && rate < self.usual_rate * DEGRADED_SHARE {
            self.degraded(rate, now);
        } else {
            self.healthy(rate);
        }
        self.sampled_at = now;
        self.sampled_posts = posts;
        // Too old to change any answer.
        while self.outages.front().is_some_and(|outage| now - outage.end > 2 * MAX_EXCUSED) {
            self.outages.pop_front();
        }
    }

    fn healthy(&mut self, rate: f64) {
        self.low_since = None;
        if std::mem::take(&mut self.is_down) {
            let duration = self.outages.back().map_or(0, |o| (o.end - o.start).as_millis());
            let duration = u64::try_from(duration).unwrap_or_default();
            log::info("[GSI] Ingress recovered", json!({ "durationMs": duration }));
        }
        if self.healthy_samples == 0 {
            self.usual_rate = rate;
        } else {
            self.usual_rate += SAMPLE_WEIGHT * (rate - self.usual_rate);
        }
        self.healthy_samples += 1;
    }

    fn degraded(&mut self, rate: f64, now: Instant) {
        let start = *self.low_since.get_or_insert(self.sampled_at);
        if now - start < MIN_OUTAGE {
            return;
        }
        match self.outages.back_mut().filter(|_| self.is_down) {
            Some(outage) => outage.end = now,
            None => {
                self.is_down = true;
                self.outages.push_back(Outage { start, end: now });
                let fields = json!({
                    "perSecond": rate.round() as u64,
                    "usualPerSecond": self.usual_rate.round() as u64
                });
                log::info("[GSI] Ingress degraded", fields);
            }
        }
        if now - start >= MAX_EXCUSED {
            self.healthy_samples = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Clock {
        health: IngressHealth,
        now: Instant,
    }

    impl Clock {
        fn new() -> Self {
            let now = Instant::now();
            Self { health: IngressHealth::new(now), now }
        }

        /// Sends packets at a steady rate and returns when it ended.
        fn run(&mut self, seconds: u64, rate: u32) -> Instant {
            for _ in 0..seconds {
                (0..rate).for_each(|_| self.health.record());
                self.now += Duration::from_secs(1);
                self.health.sample(self.now);
            }
            self.now
        }
    }

    #[test]
    fn counts_every_packet() {
        let mut clock = Clock::new();
        clock.run(2, 200);
        clock.health.record();
        assert_eq!(clock.health.total_posts(), 401);
    }

    #[test]
    fn counts_seconds_with_under_half_the_usual_traffic() {
        let mut clock = Clock::new();
        let start = clock.run(120, 200);
        let end = clock.run(90, 20);
        let now = clock.run(30, 200);
        let downtime = |from| clock.health.downtime(from, now).as_secs();
        assert_eq!(downtime(start - Duration::from_secs(30)), 90);
        assert_eq!(downtime(start + Duration::from_secs(60)), 30);
        assert_eq!(downtime(end), 0);
    }

    #[test]
    fn ignores_short_dips() {
        let mut clock = Clock::new();
        let start = clock.now;
        for (seconds, rate) in [(120, 200), (1, 30), (2, 200), (1, 30), (2, 200), (4, 0), (10, 200)]
        {
            clock.run(seconds, rate);
        }
        assert!(clock.health.downtime(start, clock.now).is_zero());
    }

    #[test]
    fn does_not_judge_thin_or_new_traffic() {
        for (seconds, rate, quiet) in [(120, 10, 90), (30, 200, 20)] {
            let mut clock = Clock::new();
            let start = clock.now;
            clock.run(seconds, rate);
            clock.run(quiet, 0);
            assert!(clock.health.downtime(start, clock.now).is_zero(), "{rate} per second");
        }
    }

    #[test]
    fn excuses_ten_minutes_of_a_long_outage() {
        let mut clock = Clock::new();
        let start = clock.run(120, 200);
        let end = clock.run(20 * 60, 0);
        assert_eq!(clock.health.downtime(start, end), MAX_EXCUSED);
        assert!(clock.health.downtime(start + MAX_EXCUSED, end).is_zero());
    }

    #[test]
    fn keeps_a_game_fresh_through_an_outage_only() {
        let mut clock = Clock::new();
        let received = clock.now;
        let last_packet = clock.run(120, 200);
        assert!(!clock.health.is_fresh(received, last_packet));
        let end = clock.run(90, 0);
        assert!(clock.health.is_fresh(last_packet, end));
        let later = clock.run(76, 200);
        assert!(!clock.health.is_fresh(last_packet, later));
    }
}
