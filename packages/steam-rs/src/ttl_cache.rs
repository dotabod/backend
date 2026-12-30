//! Remembers a limited number of accounts for ten minutes, and shares lookups that are running.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::Shared;
use futures_util::FutureExt;
use tokio::sync::oneshot;
use tokio::time::Instant;

pub const KEEP_FOR: Duration = Duration::from_secs(10 * 60);
pub const CAPACITY: usize = 5000;

struct Entry<V> {
    value: V,
    expires_at: Instant,
}

pub struct TtlCache<V> {
    entries: HashMap<u32, Entry<V>>,
    /// Accounts in the order they expire. Replaced entries stay until their old time.
    order: VecDeque<(u32, Instant)>,
    capacity: usize,
}

impl<V> TtlCache<V> {
    pub fn new(capacity: usize) -> Self {
        Self { entries: HashMap::new(), order: VecDeque::new(), capacity }
    }

    pub fn get(&self, account: u32) -> Option<&V> {
        let entry = self.entries.get(&account)?;
        (entry.expires_at > Instant::now()).then_some(&entry.value)
    }

    pub fn insert(&mut self, account: u32, value: V) {
        let expires_at = Instant::now() + KEEP_FOR;
        self.entries.insert(account, Entry { value, expires_at });
        self.order.push_back((account, expires_at));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns how many entries were removed.
    pub fn remove_expired(&mut self) -> usize {
        let now = Instant::now();
        self.remove_oldest_while(|_, expires_at| expires_at <= now)
    }

    pub fn enforce_capacity(&mut self) -> usize {
        let capacity = self.capacity;
        self.remove_oldest_while(|count, _| count > capacity)
    }

    fn remove_oldest_while(&mut self, remove: impl Fn(usize, Instant) -> bool) -> usize {
        let before = self.entries.len();
        while let Some(&(account, expires_at)) = self.order.front() {
            let current = self.entries.get(&account).map(|entry| entry.expires_at);
            if current == Some(expires_at) {
                if !remove(self.entries.len(), expires_at) {
                    break;
                }
                self.entries.remove(&account);
            }
            self.order.pop_front();
        }
        before - self.entries.len()
    }
}

/// Requests for the same thing wait for one lookup, which runs to its end even if they stop
/// waiting.
pub struct Lookups<K, V>(Arc<Mutex<HashMap<K, Shared<oneshot::Receiver<V>>>>>);

impl<K, V> Default for Lookups<K, V> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<K, V> Lookups<K, V>
where
    K: Clone + Eq + Hash + Send + 'static,
    V: Clone + Send + Sync + 'static,
{
    /// `None` if the lookup crashed.
    pub async fn run(&self, key: K, lookup: impl Future<Output = V> + Send + 'static) -> Option<V> {
        let answer = {
            let mut running = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            // A crashed lookup leaves its entry behind.
            running.retain(|_, answer| answer.peek().is_none_or(Result::is_ok));
            if let Some(answer) = running.get(&key) {
                answer.clone()
            } else {
                let (done, answer) = oneshot::channel();
                let answer = answer.shared();
                running.insert(key.clone(), answer.clone());
                let running = Arc::clone(&self.0);
                tokio::spawn(async move {
                    let value = lookup.await;
                    running.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
                    let _ = done.send(value);
                });
                answer
            }
        };
        answer.await.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use tokio::time::{advance, sleep};

    const ONE_MS: Duration = Duration::from_millis(1);

    #[tokio::test(start_paused = true)]
    async fn forgets_after_ten_minutes() {
        let mut cache = TtlCache::new(2);
        cache.insert(42, "card");
        advance(KEEP_FOR - ONE_MS).await;
        assert_eq!(cache.get(42), Some(&"card"));
        assert_eq!(cache.remove_expired(), 0);
        advance(ONE_MS).await;
        assert_eq!(cache.get(42), None);
        assert_eq!((cache.remove_expired(), cache.len()), (1, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn removes_the_oldest_first() {
        let mut cache = TtlCache::new(2);
        for account in [42, 43] {
            cache.insert(account, account);
            advance(ONE_MS).await;
        }
        // Replacing an entry makes it the newest.
        cache.insert(42, 42);
        advance(ONE_MS).await;
        cache.insert(44, 44);
        assert_eq!(cache.enforce_capacity(), 1);
        assert_eq!([42, 43, 44].map(|account| cache.get(account).is_some()), [true, false, true]);
        advance(KEEP_FOR - ONE_MS).await;
        assert_eq!((cache.remove_expired(), cache.len()), (1, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn shares_a_running_lookup_and_starts_a_new_one_after() {
        let lookups = Lookups::default();
        let started = Arc::new(AtomicU32::new(0));
        let lookup = || {
            let started = Arc::clone(&started);
            async move {
                sleep(ONE_MS).await;
                started.fetch_add(1, Ordering::Relaxed)
            }
        };
        let both = tokio::join!(lookups.run(42, lookup()), lookups.run(42, lookup()));
        assert_eq!(both, (Some(0), Some(0)));
        assert_eq!(lookups.run(42, lookup()).await, Some(1));
    }

    #[tokio::test]
    async fn recovers_from_a_crashed_lookup() {
        let lookups = Lookups::<_, u32>::default();
        assert_eq!(lookups.run(1, async { panic!("expected by the test") }).await, None);
        assert_eq!(lookups.run(1, async { 5 }).await, Some(5));
    }
}
