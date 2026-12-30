//! The EventSub session. Port of `event-sub-socket.ts`.
//!
//! There is only ever one, because sessions that were left behind and kept reconnecting once made
//! Twitch refuse the bot. A session ends with its task, and everything it started ends with it.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use serde_json::value::RawValue;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::{timeout, timeout_at, Instant};
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use crate::{lock, Chat};

const RETRY_AFTER: Duration = Duration::from_millis(100);
const MAX_STEPS: u32 = 10;
/// Trying again at once would keep the rate limit alive.
const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(30);
/// Until Twitch says how often it sends something.
const SILENCE: Duration = Duration::from_secs(10);
const REPLACE_SILENT_AFTER: Duration = Duration::from_secs(5);
/// What the WebSocket protocol calls a connection that ended without a goodbye.
const ABNORMAL: u16 = 1006;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Session {
    chat: Arc<Chat>,
    conduit_id: String,
    /// Failed connections in a row.
    failures: u32,
    /// How long the connection may stay silent.
    patience: Duration,
    /// Points the conduit at this session.
    assignment: JoinSet<()>,
    /// The connection that Twitch is replacing, which delivers until the new one is welcomed.
    replaced: Option<SplitSink<Socket, Message>>,
    draining: JoinSet<()>,
}

enum Ended {
    /// Twitch wants the session to continue at this address.
    Moved(String),
    Lost(u16),
    RateLimited,
    Silent,
}

/// What a message asks the session to do.
enum Request {
    Welcome(Welcome),
    Move(String),
}

#[derive(Deserialize)]
struct Frame<'a> {
    #[serde(borrow)]
    metadata: Metadata<'a>,
    #[serde(borrow)]
    payload: &'a RawValue,
}

#[derive(Deserialize)]
struct Metadata<'a> {
    message_type: &'a str,
    /// Only for events.
    subscription_type: Option<&'a str>,
}

#[derive(Deserialize)]
struct About<T> {
    session: T,
}

#[derive(Deserialize)]
struct Welcome {
    id: String,
    keepalive_timeout_seconds: Option<u64>,
}

#[derive(Deserialize)]
struct Move {
    reconnect_url: String,
}

/// Spreads connections, so that many cannot arrive at once.
fn jitter(time: Duration) -> Duration {
    time.mul_f64(rand::random_range(0.5..=1.0))
}

fn retry_after(failures: u32) -> Duration {
    jitter(RETRY_AFTER * failures.min(MAX_STEPS))
}

fn describe(code: u16) -> &'static str {
    match code {
        4000 => "Internal Server Error",
        4001 => "Client sent inbound traffic",
        4002 => "Client failed ping-pong",
        4003 => "Connection unused",
        4004 => "Reconnect grace time expired",
        4005 => "Network Timeout",
        4006 => "Network error",
        4007 => "Invalid Reconnect",
        _ => "Unknown",
    }
}

impl Chat {
    /// Ends the previous session.
    pub(crate) fn open_session(self: &Arc<Self>, conduit_id: String) {
        let session = Session {
            chat: Arc::clone(self),
            conduit_id,
            failures: 0,
            patience: SILENCE / self.speed,
            assignment: JoinSet::new(),
            replaced: None,
            draining: JoinSet::new(),
        };
        let mut current = lock(&self.eventsub.session);
        if let Some(previous) = current.take() {
            previous.abort();
        }
        *current = Some(tokio::spawn(session.run()).abort_handle());
    }

    fn set_eventsub_connected(&self, is_connected: bool) {
        self.eventsub.is_connected.store(is_connected, Ordering::Relaxed);
    }

    async fn receive(self: &Arc<Self>, text: &str) -> Option<Request> {
        let Ok(Frame { metadata, payload }) = serde_json::from_str(text) else {
            log::error("[EVENTSUB] Could not read a message", json!({}));
            return None;
        };
        // Also while a new connection is being opened.
        self.set_eventsub_connected(true);
        let payload = payload.get();
        let kind = metadata.subscription_type.unwrap_or(metadata.message_type);
        let request = match metadata.message_type {
            "notification" => self.notify(kind, payload).await.map(|()| None),
            "session_keepalive" => Ok(None),
            "revocation" => self.revoke_subscription(payload).map(|()| None),
            "session_welcome" => serde_json::from_str(payload)
                .map(|About { session }| Some(Request::Welcome(session))),
            "session_reconnect" => serde_json::from_str(payload)
                .map(|About::<Move> { session }| Some(Request::Move(session.reconnect_url))),
            _ => {
                log::warn("[EVENTSUB] Unexpected message type", json!({ "type": kind }));
                Ok(None)
            }
        };
        request.unwrap_or_else(|_| {
            // The error can quote the chat.
            log::error("[EVENTSUB] Could not read an event", json!({ "type": kind }));
            None
        })
    }
}

impl Session {
    async fn run(mut self) {
        let chat = Arc::clone(&self.chat);
        let mut url = chat.eventsub.url.clone();
        loop {
            match self.connection(&url).await {
                Ended::Moved(to) => {
                    url = to;
                    continue;
                }
                Ended::Silent => break,
                Ended::RateLimited => {
                    let delay = jitter(RATE_LIMIT_COOLDOWN);
                    log::warn(
                        "[EVENTSUB] Reconnecting after 429 (rate limited)",
                        json!({ "delayMs": delay.as_millis() as u64 }),
                    );
                    chat.set_eventsub_connected(false);
                    chat.eventsub.is_rate_limited.store(true, Ordering::Relaxed);
                    chat.wait(delay).await;
                    chat.eventsub.is_rate_limited.store(false, Ordering::Relaxed);
                }
                Ended::Lost(code) => {
                    chat.set_eventsub_connected(false);
                    self.failures += 1;
                    let delay = retry_after(self.failures);
                    log::info(
                        "[EVENTSUB] Scheduling reconnect",
                        json!({
                            "failures": self.failures,
                            "code": code,
                            "delayMs": delay.as_millis() as u64,
                            "reason": describe(code)
                        }),
                    );
                    chat.wait(delay).await;
                }
            }
            url.clone_from(&chat.eventsub.url);
        }
        self.draining.abort_all();
        chat.set_eventsub_connected(false);
        log::warn("[TWITCHCHAT] session_silenced — re-initializing in 5s", json!({}));
        chat.wait(REPLACE_SILENT_AFTER).await;
        chat.ensure_session("session_silenced");
    }

    async fn connection(&mut self, url: &str) -> Ended {
        let mut socket = match timeout(self.patience, connect_async(url)).await {
            Ok(Ok((socket, _))) => socket,
            Ok(Err(error)) => {
                let is_rate_limited =
                    matches!(&error, Error::Http(response) if response.status() == 429);
                log::error(
                    "[EVENTSUB] WebSocket error",
                    json!({ "error": error.to_string(), "rateLimited": is_rate_limited }),
                );
                return if is_rate_limited { Ended::RateLimited } else { Ended::Lost(ABNORMAL) };
            }
            Err(_) => {
                log::error("[EVENTSUB] WebSocket error", json!({ "error": "timed out" }));
                return Ended::Lost(ABNORMAL);
            }
        };
        self.failures = 0;
        log::info("[EVENTSUB] WebSocket open", json!({}));

        let mut silent_at = Instant::now() + self.patience;
        loop {
            let Ok(message) = timeout_at(silent_at, socket.next()).await else {
                self.say_goodbye(socket).await;
                return Ended::Silent;
            };
            let text = match message {
                Some(Ok(Message::Text(text))) => text,
                Some(Ok(Message::Close(frame))) => {
                    self.say_goodbye(socket).await;
                    return Ended::Lost(frame.map_or(ABNORMAL, |frame| frame.code.into()));
                }
                // Pings do not prove that events still arrive.
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return Ended::Lost(ABNORMAL),
            };
            match self.chat.receive(&text).await {
                Some(Request::Welcome(welcome)) => self.welcome(welcome).await,
                Some(Request::Move(to)) => {
                    log::info("[EVENTSUB] session_reconnect received", json!({}));
                    let (replaced, messages) = socket.split();
                    self.replaced = Some(replaced);
                    self.draining = JoinSet::new();
                    self.draining.spawn(drain(Arc::clone(&self.chat), messages));
                    return Ended::Moved(to);
                }
                None => {}
            }
            silent_at = Instant::now() + self.patience;
        }
    }

    /// Closes a connection, or answers that Twitch did. To Twitch it would otherwise look broken.
    async fn say_goodbye(&self, mut socket: Socket) {
        // The method `close` of the socket itself would not send an answer. This fails only if the
        // connection is already gone.
        let _ = self.chat.in_time(SinkExt::close(&mut socket)).await;
    }

    async fn welcome(&mut self, Welcome { id, keepalive_timeout_seconds }: Welcome) {
        log::info(
            "[EVENTSUB] Session welcome",
            json!({
                "isReconnect": self.replaced.is_some(),
                "keepaliveSeconds": keepalive_timeout_seconds,
                "sessionId": id
            }),
        );
        if let Some(seconds) = keepalive_timeout_seconds.filter(|seconds| *seconds > 0) {
            self.patience = Duration::from_secs(seconds + 1) / self.chat.speed;
        }
        let chat = Arc::clone(&self.chat);
        let conduit_id = self.conduit_id.clone();
        // This also stops pointing it at an earlier session.
        self.assignment = JoinSet::new();
        self.assignment.spawn(async move { chat.assign_shard(&id, conduit_id).await });
        if let Some(mut replaced) = self.replaced.take() {
            // Fails only if Twitch already closed it.
            let _ = replaced.close().await;
        }
    }
}

/// Handles what still arrives on a connection that is being replaced, until it is closed.
async fn drain(chat: Arc<Chat>, mut messages: SplitStream<Socket>) {
    while let Some(Ok(message)) = messages.next().await {
        if let Message::Text(text) = message {
            chat.receive(&text).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_between_half_and_all_of_the_time() {
        for _ in 0..1000 {
            let delay = jitter(RATE_LIMIT_COOLDOWN);
            assert!((RATE_LIMIT_COOLDOWN / 2..=RATE_LIMIT_COOLDOWN).contains(&delay));
        }
    }

    /// Without a limit, the wait once grew to minutes.
    #[test]
    fn retries_at_least_once_a_second() {
        for (failures, longest) in [(1, 100), (5, 500), (10, 1000), (1_000_000, 1000)] {
            assert!(retry_after(failures) <= Duration::from_millis(longest), "{failures}");
        }
    }
}
