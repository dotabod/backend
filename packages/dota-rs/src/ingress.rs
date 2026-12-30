//! Decides what happens to each GSI packet. Port of `validate-token.ts`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use serde_json::Value;

use crate::blocked_tokens::BlockedTokens;
use crate::changes::{Event, EventIndex};
use crate::http::Reply;
use crate::ingress_health::IngressHealth;
use crate::packet::{get, Object};
use crate::session::Session;

const OK: Reply = Reply { body: r#"{"status":"ok"}"#, hold: false };
const OFFLINE: Reply = Reply { body: r#"{"error":"Stream offline"}"#, hold: true };
const INVALID: Reply =
    Reply { body: r#"{"error":"Invalid token, skipping auth check"}"#, hold: true };
const MISSING: Reply =
    Reply { body: r#"{"error":"Invalid request! No token provided."}"#, hold: false };
const PENDING: Reply = Reply {
    body: r#"{"error":"Still validating token, skipping requests until auth"}"#,
    hold: false,
};

pub enum Lookup {
    Found { online: bool },
    Invalid,
    Unavailable,
}

/// What the service does with a live packet. Changes arrive before the packet itself.
pub trait Handler: Send + Sync + 'static {
    /// Called for the first packet of a token.
    fn load(&self, token: &str) -> impl Future<Output = Lookup> + Send;
    /// Called for every packet of a known user, also while the stream is offline.
    fn seen(&self, token: &str);
    fn change(&self, token: &str, event: &Event<'_>);
    fn packet(&self, token: &str, packet: &Arc<Object>);
}

pub struct Gateway<H> {
    pub handler: H,
    pub blocked: Arc<BlockedTokens>,
    pub health: Arc<IngressHealth>,
    index: EventIndex,
    is_dev: bool,
    loading: Mutex<HashSet<String>>,
    sessions: Mutex<HashMap<String, Session>>,
}

/// Ends the lookup even if the client disconnects while it runs.
struct Loading<'a> {
    loading: &'a Mutex<HashSet<String>>,
    token: &'a str,
}

impl Drop for Loading<'_> {
    fn drop(&mut self) {
        self.loading.lock().unwrap_or_else(PoisonError::into_inner).remove(self.token);
    }
}

impl<H: Handler> Gateway<H> {
    pub fn new(
        handler: H,
        blocked: Arc<BlockedTokens>,
        health: Arc<IngressHealth>,
        index: EventIndex,
        is_dev: bool,
    ) -> Self {
        Self {
            handler,
            blocked,
            health,
            index,
            is_dev,
            loading: Mutex::default(),
            sessions: Mutex::default(),
        }
    }

    pub fn sessions(&self) -> MutexGuard<'_, HashMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes sure the token has a session. Otherwise returns the reply.
    async fn find_session(&self, token: &str) -> Result<(), Reply> {
        {
            let mut loading = self.loading.lock().unwrap_or_else(PoisonError::into_inner);
            if loading.contains(token) {
                return Err(PENDING);
            }
            if self.sessions().contains_key(token) {
                return Ok(());
            }
            loading.insert(token.to_owned());
        }
        let _loading = Loading { loading: &self.loading, token };
        match self.handler.load(token).await {
            Lookup::Found { online } => {
                self.sessions().entry(token.to_owned()).or_insert_with(|| Session::new(online));
                return Ok(());
            }
            Lookup::Invalid => self.blocked.block(token),
            Lookup::Unavailable => self.blocked.block_briefly(token),
        }
        Err(INVALID)
    }

    pub async fn accept(&self, packet: Object) -> Reply {
        // Bad tokens count too, because this measures the tunnel.
        self.health.record();
        let token = match get(&packet, &["auth", "token"]) {
            None | Some(Value::Null) => return INVALID,
            Some(Value::Number(number)) if number.as_f64() == Some(0.0) => return INVALID,
            Some(Value::String(token)) => token.clone(),
            Some(_) => return MISSING,
        };
        if self.blocked.contains(&token) {
            return INVALID;
        }
        if let Err(reply) = self.find_session(&token).await {
            return reply;
        }
        self.handler.seen(&token);
        let tick = {
            let mut sessions = self.sessions();
            // Removed since the lookup, for example by a ban.
            let Some(session) = sessions.get_mut(&token) else {
                return INVALID;
            };
            session.receive(packet, Instant::now(), self.is_dev)
        };
        let Some(tick) = tick else {
            return OFFLINE;
        };
        for event in tick.events(&self.index) {
            self.handler.change(&token, &event);
        }
        self.handler.packet(&token, &tick.packet);
        OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use serde_json::json;

    use crate::store::{Store, Timing};

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    impl Recorder {
        fn add(&self, line: String) {
            self.0.lock().unwrap().push(line);
        }
    }

    impl Handler for Recorder {
        async fn load(&self, token: &str) -> Lookup {
            self.add(format!("{token} load"));
            tokio::time::sleep(Duration::from_secs(1)).await;
            match token {
                "new" => Lookup::Found { online: true },
                "down" => Lookup::Unavailable,
                _ => Lookup::Invalid,
            }
        }

        fn seen(&self, token: &str) {
            self.add(format!("{token} seen"));
        }

        fn change(&self, token: &str, event: &Event<'_>) {
            self.add(format!("{token} {} {}", event.name, event.data));
        }

        fn packet(&self, token: &str, packet: &Arc<Object>) {
            let name = get(packet, &["hero", "name"]).unwrap_or(&Value::Null);
            self.add(format!("{token} packet {name}"));
        }
    }

    impl Gateway<Recorder> {
        fn lines(&self) -> Vec<String> {
            std::mem::take(&mut self.handler.0.lock().unwrap())
        }
    }

    async fn gateway() -> Gateway<Recorder> {
        // Nothing listens there, so blocks are only kept in memory.
        let store = Store::connect("redis://127.0.0.1:1", Timing::default()).await.unwrap();
        let blocked = Arc::new(BlockedTokens::new(store));
        blocked.block("banned");
        let health = Arc::new(IngressHealth::new(Instant::now()));
        let index = EventIndex::new(["hero:alive"]);
        let gateway = Gateway::new(Recorder::default(), blocked, health, index, false);
        gateway.sessions().insert("live".to_owned(), Session::new(true));
        gateway.sessions().insert("offline".to_owned(), Session::new(false));
        gateway
    }

    fn packet(token: &Value) -> Object {
        json!({ "auth": { "token": token } }).as_object().unwrap().clone()
    }

    #[tokio::test]
    async fn dispatches_changes_before_the_packet() {
        let gateway = gateway().await;
        let packet = json!({
            "auth": { "token": "live" }, "hero": { "alive": true, "name": "Борис" },
            "previously": { "hero": { "alive": false } }
        });
        assert_eq!(gateway.accept(packet.as_object().unwrap().clone()).await, OK);
        assert_eq!(gateway.lines(), ["live seen", "live hero:alive true", "live packet \"Борис\""]);
    }

    #[tokio::test]
    async fn keeps_an_offline_packet_without_acting_on_it() {
        let gateway = gateway().await;
        assert_eq!(gateway.accept(packet(&json!("offline"))).await, OFFLINE);
        assert!(gateway.sessions()["offline"].has_pending());
        assert_eq!(gateway.lines(), ["offline seen"]);
    }

    #[tokio::test]
    async fn answers_bad_tokens_without_a_lookup() {
        let gateway = gateway().await;
        for (token, expected) in [
            (json!("banned"), INVALID),
            (json!(""), INVALID),
            (json!(null), INVALID),
            (json!(0), INVALID),
            (json!(123), MISSING),
        ] {
            assert_eq!(gateway.accept(packet(&token)).await, expected, "{token}");
        }
        assert_eq!(gateway.accept(Object::new()).await, INVALID);
        assert!(gateway.lines().is_empty());
        assert_eq!(gateway.health.total_posts(), 6);
    }

    #[tokio::test]
    async fn a_ban_counts_for_a_known_user_too() {
        let gateway = gateway().await;
        gateway.blocked.block("live");
        assert_eq!(gateway.accept(packet(&json!("live"))).await, INVALID);
        assert!(gateway.lines().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn looks_a_new_token_up_once() {
        let gateway = gateway().await;
        let send = || gateway.accept(packet(&json!("new")));
        assert_eq!(tokio::join!(send(), send()), (OK, PENDING));
        assert_eq!(send().await, OK);
        let expected = ["new load", "new seen", "new packet null", "new seen", "new packet null"];
        assert_eq!(gateway.lines(), expected);
    }

    #[tokio::test(start_paused = true)]
    async fn asks_again_soon_after_a_failed_lookup_only() {
        let gateway = gateway().await;
        for (token, lookups) in [("unknown", 1), ("down", 2)] {
            for _ in 0..2 {
                assert_eq!(gateway.accept(packet(&json!(token))).await, INVALID);
            }
            tokio::time::advance(Duration::from_secs(5 * 60)).await;
            assert_eq!(gateway.accept(packet(&json!(token))).await, INVALID);
            assert_eq!(gateway.lines().len(), lookups, "{token}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn recovers_from_a_client_that_leaves_during_the_lookup() {
        let gateway = gateway().await;
        let send = || gateway.accept(packet(&json!("new")));
        assert!(tokio::time::timeout(Duration::from_millis(500), send()).await.is_err());
        assert_eq!(send().await, OK);
    }
}
