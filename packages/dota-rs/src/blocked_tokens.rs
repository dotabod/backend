//! User IDs and Twitch IDs that cannot use the bot. Port of `invalid-tokens.ts`.
//!
//! Dead cfg files keep sending for months, so the list is kept in Redis across restarts. The
//! check on each packet only looks in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dotabod_common::database::Database;
use dotabod_common::log;
use serde_json::json;
use tokio::time::Instant;

use crate::store::Store;

const KEY_PREFIX: &str = "dotabod:invalid_token:";
/// Unknown, banned and signed-out users.
const BLOCKED_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// A failed lookup says nothing about the user, so try again soon.
const BRIEFLY: Duration = Duration::from_secs(5 * 60);

pub struct BlockedTokens {
    store: Arc<Store>,
    until: Mutex<HashMap<String, Instant>>,
}

impl BlockedTokens {
    pub fn new(store: Arc<Store>) -> Self {
        Self { store, until: Mutex::default() }
    }

    pub fn contains(&self, token: &str) -> bool {
        if token.is_empty() {
            return true;
        }
        let mut until = self.until();
        match until.get(token) {
            Some(end) if Instant::now() < *end => true,
            Some(_) => {
                until.remove(token);
                false
            }
            None => false,
        }
    }

    /// For a confirmed answer. Survives restarts.
    pub fn block(&self, token: &str) {
        if token.is_empty() {
            return;
        }
        self.remember(token, BLOCKED_FOR);
        self.persist(token, true);
    }

    /// For a lookup that failed. Limits the retries during an outage, and ends by itself.
    pub fn block_briefly(&self, token: &str) {
        self.remember(token, BRIEFLY);
    }

    pub fn unblock(&self, token: &str) {
        if token.is_empty() {
            return;
        }
        self.until().remove(token);
        self.persist(token, false);
    }

    /// Fills the list at startup, so a deployment does not look every dead token up again.
    pub async fn load(&self, database: &Database) {
        let count = self.load_stored().await;
        log::info("[USER] invalidTokens hydrated from Redis", json!({ "count": count }));
        self.load_signed_out(database).await;
    }

    async fn load_stored(&self) -> usize {
        if !self.store.is_ready() {
            log::error("[USER] invalidTokens hydrate skipped: redis not ready", json!({}));
            return 0;
        }
        let mut count = 0;
        let pattern = format!("{KEY_PREFIX}*");
        let scan = self.store.scan(&pattern, |key| {
            let token = key.strip_prefix(KEY_PREFIX).unwrap_or_default();
            if !self.contains(token) {
                // Not written back, which would extend the block on every restart.
                self.remember(token, BLOCKED_FOR);
                count += 1;
            }
        });
        if let Err(error) = scan.await {
            let error = error.to_string();
            log::error("[USER] invalidTokens hydrate Redis scan failed", json!({ "error": error }));
        }
        count
    }

    async fn load_signed_out(&self, database: &Database) {
        let query = [
            ("select", "providerAccountId,userId"),
            ("provider", "eq.twitch"),
            ("requires_refresh", "eq.true"),
        ];
        let accounts = match database.select("accounts", &query).await {
            Ok(accounts) => accounts,
            Err(error) => {
                let error = error.to_string();
                log::error("[USER] invalidTokens DB hydrate failed", json!({ "error": error }));
                return;
            }
        };
        let mut count = 0;
        for account in &accounts {
            for id in [&account["providerAccountId"], &account["userId"]] {
                if let Some(id) = id.as_str().filter(|id| !self.contains(id)) {
                    self.block(id);
                    count += 1;
                }
            }
        }
        log::info("[USER] invalidTokens hydrated from DB", json!({ "count": count }));
    }

    fn remember(&self, token: &str, duration: Duration) {
        self.until().insert(token.to_owned(), Instant::now() + duration);
    }

    fn persist(&self, token: &str, blocked: bool) {
        if !self.store.is_ready() {
            return;
        }
        let (store, token) = (Arc::clone(&self.store), token.to_owned());
        tokio::spawn(async move {
            let key = format!("{KEY_PREFIX}{token}");
            let (action, result) = if blocked {
                ("setEx", store.set_for(&key, BLOCKED_FOR.as_secs(), "1").await)
            } else {
                ("del", store.delete(&[key]).await)
            };
            if let Err(error) = result {
                // A block left behind in Redis would return at the next restart.
                let fields = json!({ "error": error.to_string(), "value": token });
                log::warn(&format!("[USER] invalidTokens redis {action} failed"), fields);
            }
        });
    }

    fn until(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.until.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
