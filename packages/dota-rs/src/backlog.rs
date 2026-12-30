//! Keeps packets that were answered but not handled yet from piling up.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::timeout;

/// Usual traffic leaves a handful unfinished.
const LIMIT: usize = 100;
/// Dota gives up on a reply after five seconds.
const PATIENCE: Duration = Duration::from_secs(1);

/// Each piece of unfinished work holds a clone, so the number of clones is the size of the backlog.
#[derive(Default)]
pub struct Backlog(Arc<()>);

impl Backlog {
    /// Starts `work` and returns at once. With too much unfinished work it returns when `work` is
    /// done. Dota sends its next packet after the reply to the last one, so that slows it down.
    pub async fn start(&self, work: impl Future<Output = ()> + Send + 'static) {
        let is_full = self.len() >= LIMIT;
        let unfinished = Arc::clone(&self.0);
        let work = tokio::spawn(async move {
            let _unfinished = unfinished;
            work.await;
        });
        if is_full {
            // Goes on in the background if it takes longer, such as while Redis does not answer.
            let _ = timeout(PATIENCE, work).await;
        }
    }

    fn len(&self) -> usize {
        Arc::strong_count(&self.0) - 1
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::{sleep, Instant};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn waits_only_while_too_much_is_unfinished() {
        let backlog = Backlog::default();
        let started = Instant::now();
        for _ in 0..LIMIT {
            backlog.start(sleep(Duration::from_millis(300))).await;
        }
        assert_eq!((backlog.len(), started.elapsed()), (LIMIT, Duration::ZERO));
        backlog.start(sleep(Duration::from_millis(200))).await;
        assert_eq!(started.elapsed().as_millis(), 200);
        sleep(Duration::from_millis(200)).await;
        assert_eq!(backlog.len(), 0);
        let again = Instant::now();
        backlog.start(sleep(Duration::from_millis(300))).await;
        assert_eq!(again.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn lets_slow_work_go_on_without_the_client() {
        let backlog = Backlog::default();
        let started = Instant::now();
        for _ in 0..=LIMIT {
            backlog.start(sleep(Duration::from_secs(10))).await;
        }
        assert_eq!((backlog.len(), started.elapsed()), (LIMIT + 1, PATIENCE));
        sleep(Duration::from_secs(10)).await;
        assert_eq!(backlog.len(), 0);
    }

    #[tokio::test]
    async fn forgets_work_that_panics() {
        let backlog = Backlog::default();
        backlog.start(async { panic!("expected by the test") }).await;
        while backlog.len() > 0 {
            tokio::task::yield_now().await;
        }
    }
}
