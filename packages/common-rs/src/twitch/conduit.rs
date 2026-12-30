//! The EventSub conduit that all subscriptions deliver to. Port of `conduit-manager.ts`.

use std::time::Duration;

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio::time::{sleep, Instant};

use super::request::{list, Answer, Request};
use super::{Error, Twitch};
use crate::log;

const REMEMBER: Duration = Duration::from_secs(24 * 60 * 60);
const RETRIES: u32 = 5;
const RETRY_AT_MOST: Duration = Duration::from_secs(30);
const CONDUITS: &str = "eventsub/conduits";
const SHARDS: &str = "eventsub/conduits/shards";

/// Locked during a lookup, so overlapping callers share it.
pub(super) type Cache = Mutex<Option<(String, Instant)>>;

#[derive(Deserialize)]
struct Conduit {
    id: String,
}

impl Twitch {
    /// Returns the conduit, and creates one if there is none. It is remembered for a day unless
    /// `refresh` is set. `None` means it failed, which is already logged.
    pub async fn conduit_id(&self, refresh: bool) -> Option<String> {
        if let Some(id) = &self.config.conduit_id {
            log::info("[CONDUIT_MANAGER] Using conduit ID from environment", json!({}));
            return Some(id.clone());
        }
        let mut cache = self.conduit.lock().await;
        match &*cache {
            Some((id, found)) if !refresh && found.elapsed() < REMEMBER => Some(id.clone()),
            _ => {
                *cache = None;
                let id = self.find_conduit().await.inspect_err(|error| {
                    log::error(
                        "[CONDUIT_MANAGER] Error obtaining conduit ID",
                        json!({ "error": error.to_string() }),
                    );
                });
                let id = id.ok()?;
                *cache = Some((id.clone(), Instant::now()));
                Some(id)
            }
        }
    }

    async fn find_conduit(&self) -> Result<String, Error> {
        log::info("[CONDUIT_MANAGER] Fetching existing conduits", json!({}));
        let mut answer = self.once(Request::get(CONDUITS)).await?;
        if answer.status == 401 {
            log::error(
                "[CONDUIT_MANAGER] Authorization error when fetching conduits",
                json!({ "status": 401 }),
            );
            self.renew_app_token().await?;
            answer = self.once(Request::get(CONDUITS)).await?;
        }
        let conduits = conduits(&answer)?;
        let total = conduits.len();
        if let Some(Conduit { id }) = conduits.into_iter().next() {
            log::info(
                "[CONDUIT_MANAGER] Using existing conduit",
                json!({ "conduitId": shorten(&id), "totalConduits": total }),
            );
            return Ok(id);
        }

        log::info("[CONDUIT_MANAGER] No existing conduits found, creating new one", json!({}));
        let body = Some(json!({ "shard_count": 1 }));
        let answer = self.once(Request { body, ..Request::new(Method::POST, CONDUITS) }).await?;
        let created = self::conduits(&answer)?.into_iter().next();
        let Conduit { id } = created.ok_or(Error::Unreadable(CONDUITS))?;
        log::info(
            "[CONDUIT_MANAGER] Successfully created new conduit",
            json!({ "conduitId": shorten(&id) }),
        );
        Ok(id)
    }

    /// Lets the conduit deliver to a WebSocket session. Tries again up to five times, minus the
    /// `retries` already used, waiting longer each time. Failures are already logged.
    pub async fn assign_shard(&self, session_id: &str, conduit_id: &str, retries: u32) -> bool {
        let body = json!({
            "conduit_id": conduit_id,
            "shards": [
                { "id": 0, "transport": { "method": "websocket", "session_id": session_id } }
            ]
        });
        for retry in retries.. {
            match self.try_to_assign_shard(&body).await {
                Ok(done) => return done,
                Err(error) => log::error(
                    "[CONDUIT_MANAGER] Failed to assign socket to shard",
                    json!({ "error": error.to_string(), "status": error.status() }),
                ),
            }
            if retry >= RETRIES {
                break;
            }
            let delay = (Duration::from_secs(1) * 2_u32.pow(retry)).min(RETRY_AT_MOST);
            log::info(
                &format!(
                    "[CONDUIT_MANAGER] Retrying shard update in {}ms, attempt {}",
                    delay.as_millis(),
                    retry + 1
                ),
                json!({}),
            );
            sleep(delay).await;
        }
        false
    }

    /// Whether Twitch accepted the shard. An error is worth another try.
    async fn try_to_assign_shard(&self, body: &Value) -> Result<bool, Error> {
        #[derive(Deserialize)]
        struct Assigned {
            #[serde(default)]
            errors: Vec<Value>,
        }
        self.renew_app_token().await?;
        let request = Request { body: Some(body.clone()), ..Request::new(Method::PATCH, SHARDS) };
        let answer = self.once(request).await?;
        if answer.status != 202 {
            return Err(answer.refusal());
        }
        let Assigned { errors } =
            serde_json::from_slice(&answer.body).map_err(|_| Error::Unreadable(SHARDS))?;
        if errors.is_empty() {
            log::info("[CONDUIT_MANAGER] Shard Updated", json!({}));
        } else {
            log::error("[CONDUIT_MANAGER] Failed to update the shard", json!({ "errors": errors }));
        }
        Ok(errors.is_empty())
    }
}

fn conduits(answer: &Answer) -> Result<Vec<Conduit>, Error> {
    if answer.is_success() {
        list(CONDUITS, &answer.body)
    } else {
        Err(answer.refusal())
    }
}

/// Enough of an ID to recognize it in the logs.
fn shorten(id: &str) -> String {
    format!("{}...", id.chars().take(8).collect::<String>())
}
