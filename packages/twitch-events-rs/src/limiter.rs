//! Runs requests to Twitch one at a time and stops when the rate limit is used up. Port of
//! `rate-limiter-core.ts`.

use std::fmt::Display;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dotabod_common::log;
use dotabod_common::twitch::Limits;
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::time::sleep;

const WINDOW_MS: i64 = 60_000;

struct Budget {
    limit: i64,
    remaining: i64,
    /// In Unix milliseconds.
    reset: i64,
}

pub struct Limiter {
    budget: Mutex<Budget>,
    /// Hands out turns in the order they were asked for.
    turn: tokio::sync::Mutex<()>,
    waiting: AtomicUsize,
    speed: u32,
}

impl Limiter {
    /// `speed` divides the waits. It is 1 outside of tests.
    pub fn new(speed: u32) -> Self {
        let reset = now() + WINDOW_MS;
        Self {
            budget: Mutex::new(Budget { limit: 800, remaining: 800, reset }),
            turn: tokio::sync::Mutex::default(),
            waiting: AtomicUsize::new(0),
            speed,
        }
    }

    /// The task starts once all earlier ones are done, so it must not run another one.
    pub async fn run<T, E: Display>(
        &self,
        task: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let _turn = self.turn.lock().await;
        self.waiting.fetch_sub(1, Ordering::Relaxed);
        self.wait_for_capacity().await;
        let result = task.await;
        match &result {
            Ok(_) => {
                let mut budget = self.budget();
                budget.remaining = (budget.remaining - 1).max(0);
            }
            Err(error) => {
                log::warn("[RateLimiter] Task failed", json!({ "error": error.to_string() }));
            }
        }
        let waiting = self.waiting();
        if waiting > 0 && waiting.is_multiple_of(100) {
            log::info(
                "[RateLimiter] Queue status",
                json!({ "rateLimit": self.budget().remaining, "remaining": waiting }),
            );
        }
        result
    }

    /// Takes over what Twitch said about the limit.
    pub fn update(&self, limits: Limits) {
        let mut budget = self.budget();
        budget.limit = limits.limit.unwrap_or(budget.limit);
        budget.remaining = limits.remaining.unwrap_or(budget.remaining);
        budget.reset = limits.reset.map_or(budget.reset, |seconds| seconds * 1000);
    }

    /// For the logs.
    pub fn status(&self) -> Value {
        json!({ "queueLength": self.waiting(), "remaining": self.budget().remaining })
    }

    fn waiting(&self) -> usize {
        self.waiting.load(Ordering::Relaxed)
    }

    fn budget(&self) -> MutexGuard<'_, Budget> {
        self.budget.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn wait_for_capacity(&self) {
        let wait = {
            let mut budget = self.budget();
            if budget.remaining > 0 {
                return;
            }
            let wait = budget.reset - now();
            if wait <= 0 {
                budget.remaining = budget.limit;
                budget.reset = now() + WINDOW_MS;
                return;
            }
            Duration::from_millis(wait.unsigned_abs())
        };
        log::info(
            "[RateLimiter] Rate limit reached, waiting...",
            json!({ "delay": wait.as_secs_f64().round(), "queueLength": self.waiting() }),
        );
        sleep(wait / self.speed).await;
        let mut budget = self.budget();
        budget.remaining = budget.limit;
    }
}

fn now() -> i64 {
    Timestamp::now().as_millisecond()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::future::join_all;
    use tokio::time::Instant;

    fn limits(remaining: i64, reset_in: i64) -> Limits {
        let reset = Some(Timestamp::now().as_second() + reset_in);
        Limits { limit: Some(50), remaining: Some(remaining), reset }
    }

    async fn use_one(limiter: &Limiter) -> i64 {
        limiter.run(async { Ok::<_, String>(()) }).await.unwrap();
        limiter.budget().remaining
    }

    #[tokio::test]
    async fn runs_tasks_one_at_a_time_in_order() {
        let limiter = Limiter::new(1);
        let order = Mutex::new(vec![]);
        join_all((0..3).map(|task| {
            let order = &order;
            limiter.run(async move {
                order.lock().unwrap().push((task, "starts"));
                sleep(Duration::from_millis(1)).await;
                order.lock().unwrap().push((task, "ends"));
                Ok::<_, String>(())
            })
        }))
        .await;
        let expected = [0, 1, 2].map(|task| [(task, "starts"), (task, "ends")]).concat();
        assert_eq!(*order.lock().unwrap(), expected);
        assert_eq!(limiter.waiting(), 0);
    }

    #[tokio::test]
    async fn counts_down_only_for_tasks_that_worked() {
        let limiter = Limiter::new(1);
        limiter.update(limits(10, 60));
        limiter.update(Limits::default());
        assert_eq!(use_one(&limiter).await, 9);
        assert_eq!(limiter.run(async { Err::<(), _>("no") }).await, Err("no"));
        assert_eq!(limiter.budget().remaining, 9);
    }

    #[tokio::test]
    async fn waits_for_the_reset_when_the_limit_is_used_up() {
        let limiter = Limiter::new(100);
        limiter.update(limits(0, 10));
        let started = Instant::now();
        assert_eq!(use_one(&limiter).await, 49);
        assert!(started.elapsed() >= Duration::from_millis(80));

        limiter.update(limits(0, -5));
        let started = Instant::now();
        assert_eq!(use_one(&limiter).await, 49);
        assert!(started.elapsed() < Duration::from_millis(80));
    }
}
