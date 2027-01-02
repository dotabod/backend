//! What every part of the service shares: one `App`, passed around as `&Arc<App>`.
//!
//! - Find a streamer: `app.find(who)` loads them if needed, `app.channels.get(who)` only looks in
//!   memory, `app.channels.by_name(name)` looks them up by name.
//! - Read their state: `channel.view()` copies it as it is now. Take one at the start of a piece
//!   of work and again after waiting for something. Change it with `channel.update(..)`.
//! - Write in chat: `app.say(..)` waits for the stream delay and checks the streamer's settings,
//!   `app.reply(..)` answers a viewer with one or more lines, `app.whisper(..)` writes privately.
//! - Do something later: `app.queue.add(delay, work)`, and `app.queue.cancel(id)`.
//! - See who plays: `app.roster(&view)`.
//!
//! Locks are only held inside the methods of `Channel`, `Channels` and `Queue`, never across an
//! await.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dotabod_common::database::Database;
use dotabod_common::i18n::I18n;
use dotabod_common::log;
use dotabod_common::mongo::Mongo;
use dotabod_common::socket_client::{Incoming, SocketClient};
use dotabod_common::twitch::Twitch;
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::{interval, sleep, Instant, MissedTickBehavior};

use crate::accounts::{self, Who};
use crate::backlog::Backlog;
use crate::blocked_tokens::BlockedTokens;
use crate::channel::{Channel, Channels, View};
use crate::chat::send_whispers;
use crate::config::Config;
use crate::events::UnknownEvents;
use crate::ingress_health::IngressHealth;
use crate::match_ids::MatchIds;
use crate::overlay_socket::{self, Overlays};
use crate::profanity::Moderator;
use crate::queue::Queue;
use crate::ranks::Profiles;
use crate::setup_signals::SetupSignals;
use crate::store::Store;
use crate::streamer::Streamer;
use crate::translation::Translator;

const QUEUE_EVERY: Duration = Duration::from_secs(1);
const LOOKUP_CHECKS: u32 = 20;
const LOOKUP_CHECK_EVERY: Duration = Duration::from_millis(100);

pub struct App {
    pub config: Config,
    pub channels: Channels,
    pub queue: Queue,
    pub store: Arc<Store>,
    pub database: Arc<Database>,
    pub mongo: Mongo,
    pub twitch: Twitch,
    pub steam: SocketClient,
    pub chat: SocketClient,
    pub events: SocketClient,
    pub overlays: Overlays,
    pub blocked: Arc<BlockedTokens>,
    /// Matches whose draft was seen.
    pub draft_starts: MatchIds,
    pub(crate) announced_matches: MatchIds,
    /// Matches with a clip of the draft.
    pub draft_clips: MatchIds,
    /// Matches with a clip from the middle of the game.
    pub game_clips: MatchIds,
    pub signals: Arc<SetupSignals>,
    pub health: IngressHealth,
    /// Hides offensive names and texts.
    pub moderator: Moderator,
    /// Translates in-game chat. `None` without a key.
    pub translator: Option<Translator>,
    /// For anything that has no client of its own. Set a timeout on each request.
    pub http: reqwest::Client,
    pub(crate) profiles: Profiles,
    pub(crate) started: mpsc::UnboundedSender<Arc<Channel>>,
    pub(crate) unknown_events: UnknownEvents,
    pub(crate) backlog: Backlog,
    pub(crate) whispers: mpsc::UnboundedSender<(String, String)>,
    looking_up: Mutex<HashSet<String>>,
    translations: Mutex<Arc<I18n>>,
}

/// What `main` connects to the `App`: events from the other services, and the socket server.
pub struct Inputs {
    pub overlays: overlay_socket::Server,
    pub steam: mpsc::UnboundedReceiver<Incoming>,
    pub chat: mpsc::UnboundedReceiver<Incoming>,
    pub events: mpsc::UnboundedReceiver<Incoming>,
    /// Streamers whose match just began, to run the commands they want then.
    pub matches: mpsc::UnboundedReceiver<Arc<Channel>>,
}

pub enum Lookup {
    Found(Arc<Channel>),
    /// There is no such user, they may not use the bot, or the database did not answer.
    Blocked,
    /// Another task is looking the same user up.
    Running,
}

/// Ends a lookup even if the client disconnects while it runs.
struct LookingUp<'a> {
    app: &'a App,
    key: &'a str,
}

impl<'a> LookingUp<'a> {
    fn start(app: &'a App, key: &'a str) -> Option<Self> {
        let mut running = app.looking_up.lock().unwrap_or_else(PoisonError::into_inner);
        // Not `then_some`: dropping an unused guard would wait for the lock held here.
        running.insert(key.to_owned()).then(|| Self { app, key })
    }
}

impl Drop for LookingUp<'_> {
    fn drop(&mut self) {
        let mut running = self.app.looking_up.lock().unwrap_or_else(PoisonError::into_inner);
        running.remove(self.key);
    }
}

impl App {
    /// Connects to everything and starts the queue. Outages of the other services, also at the
    /// start, end by themselves. Fails only if an address is invalid.
    pub async fn start(
        config: Config,
        translations: I18n,
    ) -> Result<(Arc<Self>, Inputs), Box<dyn std::error::Error>> {
        let database = Arc::new(Database::new(&config.database_url, &config.database_secret)?);
        let store = Store::connect(&config.redis_url, config.redis_timing).await?;
        let (steam, steam_events) = SocketClient::connect(&config.steam_url);
        let (chat, chat_events) = SocketClient::connect(&config.chat_url);
        let (events, service_events) = SocketClient::connect(&config.events_url);
        let (overlays, server) = Overlays::new();
        let (whispers, waiting) = mpsc::unbounded_channel();
        let (started, matches) = mpsc::unbounded_channel();
        let http = reqwest::Client::new();
        tokio::spawn(send_whispers(chat.clone(), waiting));
        let app = Arc::new(Self {
            channels: Channels::default(),
            queue: Queue::default(),
            blocked: Arc::new(BlockedTokens::new(Arc::clone(&store))),
            draft_starts: MatchIds::default(),
            announced_matches: MatchIds::default(),
            draft_clips: MatchIds::default(),
            game_clips: MatchIds::default(),
            moderator: Moderator::from_env(http.clone()),
            translator: config
                .deepl
                .as_ref()
                .map(|deepl| Translator::new(http.clone(), &deepl.url, &deepl.key)),
            unknown_events: UnknownEvents::default(),
            backlog: Backlog::default(),
            signals: SetupSignals::new(Arc::clone(&database)),
            health: IngressHealth::new(Instant::now()),
            mongo: Mongo::new(&config.mongo_url),
            twitch: Twitch::new(config.twitch.clone(), Arc::clone(&database))?,
            http,
            profiles: Profiles::default(),
            looking_up: Mutex::default(),
            translations: Mutex::new(Arc::new(translations)),
            config,
            store,
            database,
            steam,
            chat,
            events,
            overlays,
            whispers,
            started,
        });
        let queue = Arc::downgrade(&app);
        tokio::spawn(async move {
            let mut ticks = interval(QUEUE_EVERY);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                let now = ticks.tick().await;
                let Some(app) = queue.upgrade() else { return };
                app.queue.run_due(now);
            }
        });
        let inputs = Inputs {
            overlays: server,
            steam: steam_events,
            chat: chat_events,
            events: service_events,
            matches,
        };
        Ok((app, inputs))
    }

    /// A text in the streamer's language. `options` holds the variables, `count` and `context`.
    pub fn t(&self, streamer: &Streamer, key: &str, options: Value) -> String {
        self.translations().t(&streamer.locale, key, &options)
    }

    pub fn translations(&self) -> Arc<I18n> {
        Arc::clone(&self.translations.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn set_translations(&self, translations: I18n) {
        *self.translations.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(translations);
    }

    /// Whether the packet in `view` still describes the game.
    pub fn is_fresh(&self, view: &View) -> bool {
        view.received.is_some_and(|received| self.health.is_fresh(received, Instant::now()))
    }

    /// Finds a streamer in memory or in the database. Waits up to two seconds for a lookup of the
    /// same user that is already running.
    pub async fn find(self: &Arc<Self>, who: Who<'_>) -> Option<Arc<Channel>> {
        for _ in 0..=LOOKUP_CHECKS {
            match self.look_up(who).await {
                Lookup::Found(channel) => return Some(channel),
                Lookup::Blocked => return None,
                Lookup::Running => sleep(LOOKUP_CHECK_EVERY).await,
            }
        }
        None
    }

    /// Like `find`, but does not wait for another lookup. The only place that decides how long a
    /// failed lookup blocks a user.
    pub async fn look_up(self: &Arc<Self>, who: Who<'_>) -> Lookup {
        let (Who::Token(key) | Who::TwitchId(key)) = who;
        if self.blocked.contains(key) {
            return Lookup::Blocked;
        }
        if let Some(channel) = self.channels.get(who) {
            return Lookup::Found(channel);
        }
        let Some(_running) = LookingUp::start(self, key) else {
            return Lookup::Running;
        };
        let loaded = match accounts::load(&self.database, who).await {
            Ok(Some(loaded)) => loaded,
            Ok(None) => {
                self.blocked.block(key);
                return Lookup::Blocked;
            }
            Err(error) => {
                let fields = json!({ "error": error.to_string(), "lookupToken": key });
                log::error("[USER] users lookup failed", fields);
                self.blocked.block_briefly(key);
                return Lookup::Blocked;
            }
        };
        let channel = match self.channels.add(loaded) {
            Ok(channel) => channel,
            Err(existing) => return Lookup::Found(existing),
        };
        self.blocked.unblock(&channel.token);
        if !channel.view().disabled {
            self.send_medal(&channel);
            self.send_record(&channel, false);
        }
        Lookup::Found(channel)
    }

    /// Removes a streamer from memory, so that they are loaded again when needed. Does not change
    /// whether they are blocked.
    pub async fn forget(&self, channel: &Channel) {
        channel.update(|state| {
            state.disabled = true;
            state.game.multi_account = None;
        });
        let view = channel.view();
        self.twitch.forget(&view.streamer.twitch_id);
        self.delete_match_data(channel).await;
        self.channels.remove(&channel.token);
    }

    pub fn lookups_running(&self) -> usize {
        self.looking_up.lock().unwrap_or_else(PoisonError::into_inner).len()
    }
}

/// Differs between calls and between restarts.
pub(crate) fn unique_id() -> String {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    format!("{:x}-{call:x}", Timestamp::now().as_nanosecond())
}
