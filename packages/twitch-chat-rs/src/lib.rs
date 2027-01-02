//! Relays Twitch chat and channel events to dota and sends its replies. Port of
//! `packages/twitch-chat`.
//!
//! Twitch delivers the events of every channel through one conduit, which the Twitch events
//! service owns. This service opens an EventSub session, points the conduit at it and passes on
//! what arrives.

mod delivery;
mod disabling;
mod eventsub;
mod fit;
mod link;
mod notifications;
mod recent;
mod relay;
mod replies;
mod sockets;
mod users;
mod votes;

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use dotabod_common::database::Database;
use dotabod_common::socket_client::SocketClient;
use dotabod_common::twitch::Twitch;
use socketioxide::SocketIo;
use tokio::task::AbortHandle;
use tokio::time::error::Elapsed;
use tokio::time::{sleep, timeout};

use disabling::Disabling;
pub use link::Link;
use link::Request;
use recent::Recent;
use replies::Replies;

/// For anything that holds up a reply or the ones after it.
const TIMEOUT: Duration = Duration::from_secs(15);

pub struct Chat {
    database: Arc<Database>,
    twitch: Twitch,

    sockets: SocketIo,
    /// How many clients are connected, which is only dota.
    clients: AtomicUsize,

    /// The Twitch events service.
    events: SocketClient,
    conduit_requests: Mutex<Vec<Request>>,
    eventsub: EventSub,

    replies: Mutex<Replies>,
    disabling: Mutex<Disabling>,
    /// Channels that just went online.
    online: Mutex<Recent<String>>,
    /// Users that just revoked something.
    revoked: Mutex<Recent<String>>,
    speed: u32,
}

struct EventSub {
    url: String,
    session: Mutex<Option<AbortHandle>>,
    is_connected: AtomicBool,
    is_starting: AtomicBool,
    /// Twitch refused the last connection because there were too many.
    is_rate_limited: AtomicBool,
}

pub struct Settings<'a> {
    pub events_url: &'a str,
    pub eventsub_url: String,
    /// Divides all waits. It is 1 outside of tests.
    pub speed: u32,
}

pub struct Service {
    pub chat: Arc<Chat>,
    /// The Socket.IO server for dota with all its handlers.
    pub sockets: Router,
    /// Run this to open the EventSub session and keep it alive.
    pub link: Link,
}

impl Service {
    pub fn new(database: Arc<Database>, twitch: Twitch, settings: Settings<'_>) -> Self {
        let Settings { events_url, eventsub_url, speed } = settings;
        let (events, incoming) = SocketClient::connect(events_url);
        let (router, sockets) = sockets::build();
        let chat = Arc::new(Chat {
            database,
            twitch,
            sockets,
            clients: AtomicUsize::new(0),
            events,
            conduit_requests: Mutex::default(),
            eventsub: EventSub {
                url: eventsub_url,
                session: Mutex::default(),
                is_connected: AtomicBool::new(false),
                is_starting: AtomicBool::new(false),
                is_rate_limited: AtomicBool::new(false),
            },
            replies: Mutex::new(Replies::new(replies::REMEMBER / speed)),
            disabling: Mutex::new(Disabling::new(disabling::REMEMBER / speed)),
            online: Mutex::new(Recent::new(users::OFFLINE_AFTER / speed)),
            revoked: Mutex::new(Recent::new(notifications::REVOKE_ONCE_IN / speed)),
            speed,
        });
        sockets::attach(&chat);
        Self { link: Link::new(Arc::clone(&chat), incoming), chat, sockets: router }
    }
}

impl Chat {
    pub fn twitch(&self) -> &Twitch {
        &self.twitch
    }

    pub fn is_eventsub_connected(&self) -> bool {
        self.eventsub.is_connected.load(Ordering::Relaxed)
    }

    fn has_clients(&self) -> bool {
        self.clients.load(Ordering::Relaxed) > 0
    }

    fn forget_expired(&self) {
        lock(&self.replies).expire();
        lock(&self.online).expire();
        lock(&self.revoked).expire();
    }

    async fn wait(&self, time: Duration) {
        sleep(time / self.speed).await;
    }

    async fn in_time<T>(&self, operation: impl Future<Output = T>) -> Result<T, Elapsed> {
        timeout(TIMEOUT / self.speed, operation).await
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
