//! Remembers what happened a moment ago.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::Duration;

use tokio::time::Instant;

pub struct Recent<K> {
    window: Duration,
    seen: HashMap<K, Instant>,
}

impl<K: Eq + Hash> Recent<K> {
    pub fn new(window: Duration) -> Self {
        Self { window, seen: HashMap::new() }
    }

    pub fn contains(&self, key: &K) -> bool {
        self.seen.get(key).is_some_and(|at| at.elapsed() < self.window)
    }

    pub fn insert(&mut self, key: K) {
        self.seen.insert(key, Instant::now());
    }

    /// Whether it is new. A repeat does not extend the time.
    pub fn accept(&mut self, key: K) -> bool {
        let is_new = !self.contains(&key);
        if is_new {
            self.insert(key);
        }
        is_new
    }

    pub fn expire(&mut self) {
        self.seen.retain(|_, at| at.elapsed() < self.window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::advance;

    #[tokio::test(start_paused = true)]
    async fn repeats_do_not_extend_the_window() {
        let mut recent = Recent::new(Duration::from_secs(3));
        assert!(recent.accept("alice"));
        advance(Duration::from_millis(2999)).await;
        assert!(!recent.accept("alice"));
        advance(Duration::from_millis(1)).await;
        assert!(recent.accept("alice"));
    }

    #[tokio::test(start_paused = true)]
    async fn forgets_a_burst_but_keeps_the_latest() {
        let mut recent = Recent::new(Duration::from_secs(3));
        for id in 0..8000 {
            recent.insert(id);
        }
        advance(Duration::from_secs(1)).await;
        recent.insert(8000);
        advance(Duration::from_secs(2)).await;
        recent.expire();
        assert_eq!(recent.seen.keys().collect::<Vec<_>>(), [&8000]);
        advance(Duration::from_secs(1)).await;
        recent.expire();
        assert!(recent.seen.is_empty());
    }
}
