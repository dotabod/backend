//! Points out viewers who followed soon after creating their account. Port of
//! `check-alt-account.ts`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use dotabod_common::log;
use dotabod_common::twitch::{Error, Twitch};
use jiff::Timestamp;
use serde_json::json;

const WARN_EVERY: Duration = Duration::from_secs(5 * 60);
const DAY_MILLIS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

/// Viewers who were checked, and when chat was last told about the suspicious ones.
#[derive(Default)]
pub struct AltAccounts(HashMap<String, Option<Instant>>);

impl AltAccounts {
    /// Whether to tell chat about a viewer. `None` if they were not checked yet.
    pub fn should_warn(&mut self, name: &str, now: Instant) -> Option<bool> {
        let Some(warned) = self.0.get_mut(name)? else { return Some(false) };
        let due = now.duration_since(*warned) >= WARN_EVERY;
        if due {
            *warned = now;
        }
        Some(due)
    }

    /// Remembers the result of `check`, after which chat is told at once.
    pub fn remember(&mut self, name: &str, suspicious: bool, now: Instant) {
        self.0.insert(name.to_owned(), suspicious.then_some(now));
    }
}

/// Failed checks count as harmless and are not repeated.
pub async fn check(twitch: &Twitch, channel: &str, channel_id: &str, user: (&str, &str)) -> bool {
    let (user_id, name) = user;
    let dates = async {
        let Some(account) = twitch.user_by_login(name).await? else { return Ok(None) };
        let followed = twitch.followed_at(channel_id, user_id).await?;
        Ok::<_, Error>(followed.map(|followed| (account.created_at, followed)))
    };
    match dates.await {
        Ok(dates) => dates.is_some_and(|(created, followed)| is_suspicious(created, followed)),
        Err(error) => {
            let fields = json!({ "channel": channel, "error": error.to_string(), "user": name });
            log::error("Error checking alt account", fields);
            false
        }
    }
}

fn is_suspicious(created: Timestamp, followed: Timestamp) -> bool {
    let millis = followed.as_millisecond() - created.as_millisecond();
    (0.0..10.0).contains(&(millis as f64 / DAY_MILLIS).ceil())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::SignedDuration;

    #[test]
    fn suspects_accounts_that_follow_within_nine_days() {
        let created: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        for (hours, expected) in [(2, true), (5 * 24, true), (9 * 24, true), (10 * 24, false)] {
            let followed = created + SignedDuration::from_hours(hours);
            assert_eq!(is_suspicious(created, followed), expected, "{hours} hours");
        }
        assert!(!is_suspicious(created, created - SignedDuration::from_hours(48)));
    }

    #[test]
    fn warns_every_five_minutes() {
        let (mut accounts, now) = (AltAccounts::default(), Instant::now());
        assert_eq!(accounts.should_warn("a", now), None);
        accounts.remember("a", true, now);
        accounts.remember("b", false, now);
        assert_eq!(accounts.should_warn("a", now), Some(false));
        assert_eq!(accounts.should_warn("a", now + WARN_EVERY), Some(true));
        assert_eq!(accounts.should_warn("a", now + WARN_EVERY), Some(false));
        assert_eq!(accounts.should_warn("b", now + WARN_EVERY), Some(false));
    }
}
