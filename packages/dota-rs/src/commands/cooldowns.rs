//! How often a command may be used in each channel.

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const DEFAULT: Duration = Duration::from_secs(15);

struct Started {
    at: Instant,
    lasts: Duration,
}

#[derive(Default)]
pub struct Cooldowns(HashMap<(String, &'static str), Started>);

impl Cooldowns {
    /// Starts the cooldown if it is not running. Node does this before it checks permissions,
    /// so a viewer who may not use a command still blocks it for everyone.
    pub fn is_running(
        &mut self,
        channel_id: &str,
        command: &'static str,
        lasts: Duration,
        now: Instant,
    ) -> bool {
        if lasts.is_zero() {
            return false;
        }
        let key = (channel_id.to_owned(), command);
        if self.0.get(&key).is_some_and(|started| started.is_running(now)) {
            return true;
        }
        self.0.insert(key, Started { at: now, lasts });
        false
    }

    /// Starts the cooldown again, even if it is running.
    pub fn restart(
        &mut self,
        channel_id: &str,
        command: &'static str,
        lasts: Duration,
        now: Instant,
    ) {
        if !lasts.is_zero() {
            self.0.insert((channel_id.to_owned(), command), Started { at: now, lasts });
        }
    }

    /// Frees the cooldowns that have ended.
    pub fn clean(&mut self, now: Instant) {
        self.0.retain(|_, started| started.is_running(now));
        self.0.shrink_to_fit();
    }
}

impl Started {
    fn is_running(&self, now: Instant) -> bool {
        now.duration_since(self.at) < self.lasts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_per_channel_and_command() {
        let start = Instant::now();
        let mut cooldowns = Cooldowns::default();
        assert!(!cooldowns.is_running("1", "np", DEFAULT, start));
        assert!(cooldowns.is_running("1", "np", DEFAULT, start + DEFAULT / 2));
        assert!(!cooldowns.is_running("1", "gm", DEFAULT, start));
        assert!(!cooldowns.is_running("2", "np", DEFAULT, start));
        assert!(!cooldowns.is_running("1", "np", DEFAULT, start + DEFAULT));
        assert!(!cooldowns.is_running("1", "won", Duration::ZERO, start));
        assert!(!cooldowns.is_running("1", "won", Duration::ZERO, start));
    }

    #[test]
    fn cleaning_keeps_running_cooldowns() {
        let start = Instant::now();
        let mut cooldowns = Cooldowns::default();
        cooldowns.is_running("1", "np", DEFAULT, start);
        cooldowns.restart("1", "recent", DEFAULT * 2, start);
        cooldowns.clean(start + DEFAULT);
        assert_eq!(cooldowns.0.len(), 1);
        assert!(cooldowns.is_running("1", "recent", DEFAULT * 2, start + DEFAULT));
    }
}
