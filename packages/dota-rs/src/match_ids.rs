//! Remembers matches that something was already done for. Port of `match-id-memory.ts`.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// Longer than any match and its draft.
const REMEMBER_FOR: Duration = Duration::from_secs(6 * 60 * 60);
/// Far more than are played at once, so this only guards the memory.
const LIMIT: usize = 20_000;

#[derive(Default)]
pub struct MatchIds(Mutex<HashMap<String, Instant>>);

impl MatchIds {
    /// Returns whether the match was not remembered yet. A packet without a match ID is never
    /// remembered, because it would hold back every later one.
    pub fn insert(&self, match_id: &str) -> bool {
        if match_id.is_empty() {
            return true;
        }
        let now = Instant::now();
        let mut until = self.until();
        until.retain(|_, end| now < *end);
        let is_new = until.insert(match_id.to_owned(), now + REMEMBER_FOR).is_none();
        if until.len() > LIMIT {
            let oldest = until.iter().min_by_key(|(_, end)| **end).map(|(id, _)| id.clone());
            oldest.and_then(|id| until.remove(&id));
        }
        is_new
    }

    pub fn len(&self) -> usize {
        self.until().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn until(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn remembers_a_match_until_it_must_be_over() {
        let matches = MatchIds::default();
        assert!(matches.insert("7") && !matches.insert("7"));
        assert!(matches.insert("") && matches.insert(""));
        tokio::time::advance(REMEMBER_FOR).await;
        assert!(matches.insert("8"));
        assert_eq!(matches.len(), 1);
        assert!(matches.insert("7"));
    }

    #[tokio::test(start_paused = true)]
    async fn drops_the_oldest_match_at_the_limit() {
        let matches = MatchIds::default();
        matches.insert("first");
        tokio::time::advance(Duration::from_secs(1)).await;
        for id in 0..LIMIT {
            matches.until().insert(id.to_string(), Instant::now() + REMEMBER_FOR);
        }
        matches.insert("last");
        assert!(!matches.until().contains_key("first"));
    }
}
