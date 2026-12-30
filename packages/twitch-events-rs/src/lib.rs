//! Keeps the Twitch event subscriptions of every streamer alive. Port of `packages/twitch-events`.
//!
//! Twitch delivers the events themselves to the chat service, which asks this one for the conduit
//! they arrive on. After a start, all subscriptions are read once from Twitch and missing ones are
//! created. From then on the database announces new, returning and leaving streamers, and a check
//! every five minutes repairs what was missed.

pub mod event;
pub mod http;
pub mod limiter;
pub mod sockets;
pub mod subscriptions;

mod accounts;
mod health_check;
mod reconcile;
mod revoke;
mod scan;
mod subscribe;
mod users;
mod watcher;

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dotabod_common::database::Database;
use dotabod_common::twitch::Twitch;
use tokio::task::AbortHandle;
use tokio::time::{sleep, Instant};

pub use health_check::Report;
pub use users::CriticalSubscriptionFailed;
pub use watcher::CHANGES;

use event::Event;
use limiter::Limiter;
use reconcile::Reconciliation;
use subscriptions::Subscriptions;

pub struct Events {
    database: Arc<Database>,
    twitch: Twitch,
    limiter: Limiter,
    known: Mutex<Known>,
    scan: Mutex<Option<scan::Running>>,
    /// Revokes that wait whether another one for the same user follows.
    revokes: Mutex<HashMap<String, AbortHandle>>,
    reconciliation: Mutex<Reconciliation>,
    app_token_renewed: Mutex<Option<Instant>>,
    /// How many sockets are connected, which is only the chat service and dota.
    clients: AtomicUsize,
    speed: u32,
}

/// What is known about the subscriptions on Twitch.
#[derive(Default)]
struct Known {
    subscriptions: Subscriptions,
    /// Subscriptions that Twitch says exist, although their ID is unknown. Repairs made without a
    /// complete scan use this to ask only once.
    conflicts: HashMap<String, Vec<Event>>,
    /// Subscriptions that nothing uses.
    unused: Vec<String>,
    /// Until a scan has read every page, a missing subscription may still exist on Twitch.
    scanned: bool,
    failed_scans: u32,
}

impl Events {
    /// `speed` divides all waits. It is 1 outside of tests.
    pub fn new(database: Arc<Database>, twitch: Twitch, speed: u32) -> Self {
        Self {
            database,
            twitch,
            limiter: Limiter::new(speed),
            known: Mutex::default(),
            scan: Mutex::default(),
            revokes: Mutex::default(),
            reconciliation: Mutex::default(),
            app_token_renewed: Mutex::default(),
            clients: AtomicUsize::new(0),
            speed,
        }
    }

    pub fn twitch(&self) -> &Twitch {
        &self.twitch
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        lock(&self.known)
    }

    async fn wait(&self, time: Duration) {
        sleep(time / self.speed).await;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How the logs show a duration.
fn minutes(time: Duration) -> String {
    format!("{}m {}s", time.as_secs() / 60, time.as_secs() % 60)
}

fn percent(part: usize, whole: usize) -> String {
    format!("{}%", (part as f64 / whole.max(1) as f64 * 100.0).round())
}
