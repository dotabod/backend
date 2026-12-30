//! Work to do later, such as chat that waits for the stream delay. Port of `delayed-queue.ts`.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

const LONGEST_DELAY: Duration = Duration::from_secs(50 * 60);

type Work = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Names waiting work, to cancel it. Work that is due at the same time runs in the order it was
/// added.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct TaskId {
    due: Instant,
    number: u64,
}

#[derive(Default)]
struct Waiting {
    added: u64,
    work: BTreeMap<TaskId, Work>,
}

#[derive(Default)]
pub struct Queue(Mutex<Waiting>);

impl Queue {
    pub fn add(
        &self,
        delay: Duration,
        work: impl Future<Output = ()> + Send + 'static,
    ) -> TaskId {
        let mut waiting = self.waiting();
        waiting.added += 1;
        let id =
            TaskId { due: Instant::now() + delay.min(LONGEST_DELAY), number: waiting.added };
        waiting.work.insert(id, Box::pin(work));
        id
    }

    /// Does nothing once the work has started, so a bet is never left half open.
    pub fn cancel(&self, id: TaskId) {
        // Dropped after the lock is released, because dropping it can run any code.
        let _work = self.waiting().work.remove(&id);
    }

    /// Starts what is due at `now`. Called once a second, like in Node.
    pub fn run_due(&self, now: Instant) {
        loop {
            let work = {
                let mut waiting = self.waiting();
                match waiting.work.first_entry() {
                    Some(first) if first.key().due <= now => first.remove(),
                    _ => return,
                }
            };
            tokio::spawn(work);
        }
    }

    pub fn len(&self) -> usize {
        self.waiting().work.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::task::yield_now;

    const SECOND: Duration = Duration::from_secs(1);

    struct Bench {
        queue: Queue,
        done: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Bench {
        fn new() -> Self {
            Self { queue: Queue::default(), done: Arc::default() }
        }

        fn add(&self, delay: Duration, name: &'static str) -> TaskId {
            let done = Arc::clone(&self.done);
            self.queue.add(delay, async move { done.lock().unwrap().push(name) })
        }

        async fn run_after(&self, time: Duration) -> Vec<&'static str> {
            self.queue.run_due(Instant::now() + time);
            for _ in 0..5 {
                yield_now().await;
            }
            std::mem::take(&mut self.done.lock().unwrap())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn runs_work_in_order_once_it_is_due() {
        let bench = Bench::new();
        bench.add(SECOND * 2, "third");
        bench.add(SECOND, "first");
        bench.add(SECOND, "second");
        assert!(bench.run_after(Duration::from_millis(999)).await.is_empty());
        assert_eq!(bench.run_after(SECOND).await, ["first", "second"]);
        assert_eq!(bench.run_after(SECOND * 9).await, ["third"]);
        assert!(bench.queue.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn cancels_waiting_work_but_not_started_work() {
        let bench = Bench::new();
        let cancelled = bench.add(SECOND, "cancelled");
        let done = Arc::clone(&bench.done);
        let started = bench.queue.add(SECOND, async move {
            tokio::time::sleep(SECOND).await;
            done.lock().unwrap().push("finished");
        });
        bench.queue.cancel(cancelled);
        assert!(bench.run_after(SECOND).await.is_empty());
        bench.queue.cancel(started);
        tokio::time::sleep(SECOND * 2).await;
        assert_eq!(*bench.done.lock().unwrap(), ["finished"]);
    }

    #[tokio::test(start_paused = true)]
    async fn limits_the_delay() {
        let bench = Bench::new();
        bench.add(SECOND * 100_000, "late");
        assert_eq!(bench.run_after(LONGEST_DELAY).await, ["late"]);
    }
}
