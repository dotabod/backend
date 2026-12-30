//! Tells the setup wizard that packets and overlays of a user arrive. Port of
//! `setup-signals.ts`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dotabod_common::database::{Database, Error};
use dotabod_common::{log, time};
use futures_util::future::join_all;
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::task::AbortHandle;
use tokio::time::{sleep, Instant};

/// Settings written here or by the overlay page. They change too often to act on.
pub const KEYS: [&str; 5] = [
    "gsi_first_seen_at",
    "gsi_last_seen_at",
    "overlay_first_seen_at",
    "overlay_page_last_seen_at",
    "overlay_socket_last_seen_at",
];

const CONFLICT: &str = "userId,key";
/// A user who drops out costs one repeated write, which changes nothing.
const MAX_USERS: usize = 10_000;
/// Overlays send a heartbeat every minute, so every third one is written. Has to stay below the
/// five minutes after which the dashboard calls a signal old.
const WRITE_EVERY: Duration = Duration::from_secs(175);
const BATCH: usize = 50;
const BATCH_EVERY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
enum Source {
    Gsi,
    Overlay,
}

/// When each signal of a user was last written.
#[derive(Default)]
struct Written {
    gsi: Option<Instant>,
    overlay: Option<Instant>,
}

#[derive(Default)]
struct State {
    users: HashMap<Arc<str>, Written>,
    /// The users in the order they arrived.
    order: VecDeque<Arc<str>>,
    waiting: Vec<Value>,
    timer: Option<AbortHandle>,
}

pub struct SetupSignals {
    database: Arc<Database>,
    state: Mutex<State>,
}

impl SetupSignals {
    pub fn new(database: Arc<Database>) -> Arc<Self> {
        Arc::new(Self { database, state: Mutex::default() })
    }

    /// Called for every packet, also while the stream is offline.
    pub fn gsi_seen(self: &Arc<Self>, token: &str) {
        self.seen(token, Source::Gsi);
    }

    pub fn overlay_seen(self: &Arc<Self>, token: &str) {
        self.seen(token, Source::Overlay);
    }

    fn seen(self: &Arc<Self>, token: &str, source: Source) {
        let mut state = self.state();
        let now = Instant::now();
        let written = state.user(token);
        let (written, first_key, last_key) = match source {
            Source::Gsi => (&mut written.gsi, KEYS[0], KEYS[1]),
            Source::Overlay => (&mut written.overlay, KEYS[2], KEYS[4]),
        };
        if written.is_some_and(|at| now - at < WRITE_EVERY) {
            return;
        }
        let is_first = written.replace(now).is_none();
        let row = |key: &str| {
            let now = time::iso(Timestamp::now());
            json!({ "key": key, "updated_at": now, "userId": token, "value": true })
        };
        if is_first {
            tokio::spawn(write_first(Arc::clone(&self.database), row(first_key)));
        }
        state.waiting.push(row(last_key));
        if state.waiting.len() >= BATCH {
            self.flush(&mut state);
        } else if state.timer.is_none() {
            let signals = Arc::clone(self);
            let timer = tokio::spawn(async move {
                sleep(BATCH_EVERY).await;
                signals.flush(&mut signals.state());
            });
            state.timer = Some(timer.abort_handle());
        }
    }

    fn flush(&self, state: &mut State) {
        if let Some(timer) = state.timer.take() {
            timer.abort();
        }
        let rows = std::mem::take(&mut state.waiting);
        tokio::spawn(write_last(Arc::clone(&self.database), rows));
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn user(&mut self, token: &str) -> &mut Written {
        if !self.users.contains_key(token) {
            if self.users.len() >= MAX_USERS {
                if let Some(oldest) = self.order.pop_front() {
                    self.users.remove(&oldest);
                }
            }
            let token = Arc::<str>::from(token);
            self.order.push_back(Arc::clone(&token));
            self.users.insert(token, Written::default());
        }
        self.users.get_mut(token).expect("a user that was just added")
    }
}

/// The setup wizard waits for this one, so it is not batched.
async fn write_first(database: Arc<Database>, row: Value) {
    if let Err(error) = database.insert_once("settings", CONFLICT, &row).await {
        let fields =
            json!({ "error": error.to_string(), "key": row["key"], "userId": row["userId"] });
        log::info("[setup-signals] upsert failed", fields);
    }
}

async fn write_last(database: Arc<Database>, rows: Vec<Value>) {
    let count = rows.len();
    let rows = Value::Array(rows);
    let Err(error) = database.upsert("settings", CONFLICT, &rows).await else {
        return;
    };
    // One deleted account makes the database refuse the whole batch. During an outage, single
    // rows would only multiply the requests.
    let is_bad_row =
        error.code.as_ref().is_some_and(|code| code.starts_with("22") || code.starts_with("23"));
    if count > 1 && is_bad_row {
        let rows = rows.as_array().into_iter().flatten();
        let results = join_all(rows.map(|row| database.upsert("settings", CONFLICT, row))).await;
        results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .for_each(|error| report(1, error));
        return;
    }
    report(count, &error);
}

fn report(count: usize, error: &Error) {
    let fields = json!({ "count": count, "error": error.to_string() });
    log::info("[setup-signals] last-seen upsert failed", fields);
}
