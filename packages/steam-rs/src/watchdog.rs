//! Decides what to do while the Game Coordinator is gone. Port of `gc-watchdog.ts` and
//! `reconnect-backoff.ts`.

use std::time::Duration;

use tokio::time::Instant;

/// A fresh process is the only state known to be clean, so give up after this long.
const DEAD_AFTER: Duration = Duration::from_secs(180);
const RELAUNCH_EVERY: Duration = Duration::from_secs(30);

const FIRST_RETRY_MS: f64 = 5_000.0;
const LONGEST_RETRY_MS: f64 = 300_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Ready,
    Unready,
    HelloTimeout,
    LoggedOn,
    Disconnected,
    Tick,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Relaunch(String),
    Exit(String),
    Nothing,
}

pub struct Watchdog {
    /// `None` while the Game Coordinator is ready.
    down_since: Option<Instant>,
    relaunched_at: Option<Instant>,
}

impl Watchdog {
    pub fn new(now: Instant) -> Self {
        Self { down_since: Some(now), relaunched_at: None }
    }

    pub fn is_ready(&self) -> bool {
        self.down_since.is_none()
    }

    pub fn step(&mut self, event: Event, now: Instant) -> Action {
        match event {
            Event::Ready => {
                self.down_since = None;
                self.relaunched_at = None;
                Action::Nothing
            }
            Event::LoggedOn => Action::Nothing,
            Event::Tick if self.is_ready() => Action::Nothing,
            Event::Tick | Event::Unready | Event::Disconnected | Event::HelloTimeout => {
                self.check(now)
            }
        }
    }

    fn check(&mut self, now: Instant) -> Action {
        let down_for = now - *self.down_since.get_or_insert(now);
        let seconds = down_for.as_secs_f64().round();
        if down_for >= DEAD_AFTER {
            let limit = DEAD_AFTER.as_secs();
            return Action::Exit(format!(
                "GC not ready for {seconds}s (>= {limit}s ceiling); exiting for a clean restart"
            ));
        }
        if self.relaunched_at.is_some_and(|at| now - at < RELAUNCH_EVERY) {
            return Action::Nothing;
        }
        self.relaunched_at = Some(now);
        Action::Relaunch(format!("GC not ready for {seconds}s"))
    }
}

/// How long to wait before logging on again after Steam refused it. `random` is from 0 to 1.
pub fn retry_delay(attempt: u32, random: f64) -> Duration {
    let doublings = attempt.clamp(1, 30) - 1;
    let longest = (FIRST_RETRY_MS * f64::from(doublings).exp2()).min(LONGEST_RETRY_MS);
    Duration::from_millis((longest / 2.0 + random * longest / 2.0).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn starts_down_and_becomes_ready() {
        let now = Instant::now();
        let mut watchdog = Watchdog::new(now);
        assert!(!watchdog.is_ready());
        assert_eq!(watchdog.step(Event::Ready, now), Action::Nothing);
        assert!(watchdog.is_ready());
    }

    #[test]
    fn spaces_relaunches_and_then_gives_up() {
        let start = Instant::now();
        let mut watchdog = Watchdog::new(start);
        watchdog.step(Event::Ready, start);
        let relaunch = |after: u64| Action::Relaunch(format!("GC not ready for {after}s"));

        assert_eq!(watchdog.step(Event::Unready, start), relaunch(0));
        assert_eq!(watchdog.step(Event::HelloTimeout, start + seconds(29)), Action::Nothing);
        for after in [30, 60, 90, 120, 150] {
            assert_eq!(watchdog.step(Event::HelloTimeout, start + seconds(after)), relaunch(after));
            assert_eq!(watchdog.step(Event::Tick, start + seconds(after + 5)), Action::Nothing);
        }
        let reason = "GC not ready for 180s (>= 180s ceiling); exiting for a clean restart";
        let gave_up = watchdog.step(Event::HelloTimeout, start + seconds(180));
        assert_eq!(gave_up, Action::Exit(reason.to_owned()));
    }

    #[test]
    fn recovery_starts_over() {
        let start = Instant::now();
        let mut watchdog = Watchdog::new(start);
        watchdog.step(Event::Unready, start);
        watchdog.step(Event::Ready, start + seconds(170));
        let later = start + seconds(1_170);
        watchdog.step(Event::Unready, later);
        let next = watchdog.step(Event::HelloTimeout, later + seconds(30));
        assert!(matches!(next, Action::Relaunch(_)));
    }

    #[test]
    fn a_silent_connection_gives_up_too() {
        let start = Instant::now();
        for event in [Event::LoggedOn, Event::Disconnected] {
            let mut watchdog = Watchdog::new(start);
            watchdog.step(event, start);
            let action = watchdog.step(Event::Tick, start + seconds(180));
            assert!(matches!(action, Action::Exit(_)), "{event:?}");
        }
    }

    #[test]
    fn a_tick_does_nothing_while_ready() {
        let start = Instant::now();
        let mut watchdog = Watchdog::new(start);
        watchdog.step(Event::Ready, start);
        assert_eq!(watchdog.step(Event::Tick, start + seconds(10_000)), Action::Nothing);
    }

    #[test]
    fn retries_grow_up_to_a_limit() {
        let millis = |attempt, random| retry_delay(attempt, random).as_millis();
        let longest = [0, 1, 2, 3, 4, 7, 50, 1000].map(|attempt| millis(attempt, 1.0));
        assert_eq!(longest, [5_000, 5_000, 10_000, 20_000, 40_000, 300_000, 300_000, 300_000]);
        assert_eq!([1, 2, 7].map(|attempt| millis(attempt, 0.0)), [2_500, 5_000, 150_000]);
    }
}
