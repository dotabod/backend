//! Keeps an EventSub session open. Port of `conduit-setup.ts`.
//!
//! The Twitch events service knows the conduit, so nothing works before it answers. A session is
//! opened whenever that service becomes reachable, and a watchdog opens one if that was missed,
//! such as when the connection dropped while an answer was on its way.

use std::future::pending;
use std::mem;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use dotabod_common::socket_client::Incoming;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;
use tokio::time::{interval_at, sleep_until, Instant};

use crate::{lock, Chat};

const WATCHDOG: Duration = Duration::from_secs(30);
/// Every release of the Twitch events service interrupts the connection for a few seconds.
const REPORT_OUTAGE_AFTER: Duration = Duration::from_secs(60);
const RETRIES: u32 = 5;
const RETRY_AT_MOST: Duration = Duration::from_secs(30);

/// Someone waiting for the conduit.
pub type Request = oneshot::Sender<Result<String, String>>;

pub struct Link {
    chat: Arc<Chat>,
    incoming: UnboundedReceiver<Incoming>,
}

impl Link {
    pub(crate) fn new(chat: Arc<Chat>, incoming: UnboundedReceiver<Incoming>) -> Self {
        Self { chat, incoming }
    }

    pub async fn run(mut self) {
        let chat = self.chat;
        let every = WATCHDOG / chat.speed;
        let mut watchdog = interval_at(Instant::now() + every, every);
        let patience = REPORT_OUTAGE_AFTER / chat.speed;
        let mut report_at = Some(Instant::now() + patience);
        chat.ensure_session("startup");
        loop {
            let outage = async {
                match report_at {
                    Some(at) => sleep_until(at).await,
                    None => pending().await,
                }
            };
            tokio::select! {
                incoming = self.incoming.recv() => match incoming {
                    Some(Incoming::Connected) => {
                        report_at = None;
                        log::info("[TWITCHCHAT] Connected to twitch-events service", json!({}));
                        chat.ensure_session("eventsSocket connect");
                    }
                    Some(Incoming::Disconnected) => {
                        report_at = Some(Instant::now() + patience);
                        log::info(
                            "[TWITCHCHAT] Disconnected from twitch-events service",
                            json!({}),
                        );
                    }
                    Some(Incoming::Event { name, args }) => chat.receive_conduit(&name, &args),
                    None => return,
                },
                () = outage => {
                    report_at = None;
                    log::error(
                        "[TWITCHCHAT] Failed to connect to twitch-events service",
                        json!({ "error": "not reachable for a minute" }),
                    );
                }
                _ = watchdog.tick() => {
                    chat.forget_expired();
                    if chat.events.is_connected() && chat.needs_session() {
                        log::warn(
                            "[TWITCHCHAT] Watchdog: twitch-events link up but EventSub down, \
                             re-initializing",
                            json!({}),
                        );
                        chat.ensure_session("watchdog");
                    }
                }
            }
        }
    }
}

impl Chat {
    /// Leaves a session alone that is waiting because Twitch had too many connections. It
    /// connects by itself, and anything earlier would prolong the limit.
    fn needs_session(&self) -> bool {
        let is = Ordering::Relaxed;
        !self.eventsub.is_starting.load(is)
            && !self.eventsub.is_connected.load(is)
            && !self.eventsub.is_rate_limited.load(is)
    }

    /// Replaces the EventSub session unless it works.
    pub(crate) fn ensure_session(self: &Arc<Self>, reason: &'static str) {
        if !self.needs_session() {
            return;
        }
        self.eventsub.is_starting.store(true, Ordering::Relaxed);
        log::info("[TWITCHCHAT] Ensuring EventSub is initialized", json!({ "reason": reason }));
        let chat = Arc::clone(self);
        tokio::spawn(async move {
            let conduit = chat.conduit_id(false).await;
            chat.eventsub.is_starting.store(false, Ordering::Relaxed);
            match conduit {
                // The old session may have recovered while the answer was on its way.
                Ok(conduit) if chat.needs_session() => chat.open_session(conduit),
                Ok(_) => {}
                Err(error) => log::error(
                    "Exception when initializing socket",
                    json!({ "error": error, "reason": reason }),
                ),
            }
        });
    }

    async fn conduit_id(&self, refresh: bool) -> Result<String, String> {
        let (request, answer) = oneshot::channel();
        {
            let mut requests = lock(&self.conduit_requests);
            requests.retain(|other: &Request| !other.is_closed());
            requests.push(request);
        }
        log::info("[TWITCHCHAT] Requesting conduit data", json!({ "forceRefresh": refresh }));
        self.events.emit("getConduitData", [json!({ "forceRefresh": refresh })]);
        match self.in_time(answer).await {
            Ok(Ok(conduit)) => conduit,
            _ => Err("Timeout waiting for conduit data".to_owned()),
        }
    }

    fn receive_conduit(&self, name: &str, args: &[Value]) {
        let field = |key| args.first().and_then(|data| data[key].as_str());
        let conduit = match name {
            "conduitData" => field("conduitId")
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| "Invalid conduit data received".to_owned()),
            "conduitError" => {
                Err(field("error").unwrap_or("Unknown error getting conduit ID").to_owned())
            }
            _ => return,
        };
        for request in mem::take(&mut *lock(&self.conduit_requests)) {
            // It may have given up.
            let _ = request.send(conduit.clone());
        }
    }

    /// Lets Twitch deliver to a session. Until this works, the session receives nothing.
    pub(crate) async fn assign_shard(&self, session_id: &str, mut conduit_id: String) {
        for retry in 0..=RETRIES {
            if self.twitch.assign_shard(session_id, &conduit_id, retry).await || retry == RETRIES {
                return;
            }
            log::info(
                "[TWITCHCHAT] Shared conduit update failed, fetching fresh conduit",
                json!({}),
            );
            match self.conduit_id(true).await {
                Ok(fresh) => conduit_id = fresh,
                Err(error) => {
                    log::error(
                        "[TWITCHCHAT] Error updating conduit shard",
                        json!({ "error": error }),
                    );
                    let delay = Duration::from_secs(1) * 2_u32.pow(retry);
                    self.wait(delay.min(RETRY_AT_MOST)).await;
                }
            }
        }
    }
}
