//! The one session with Steam and, inside it, the one with the Dota 2 Game Coordinator (GC).
//! Port of `steam.ts` and the parts of `node-dota2` it uses.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::io::{self, BufRead, Write};
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use prost::bytes::Bytes;
use prost::Message;
use serde_json::json;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::time::{interval, interval_at, sleep, sleep_until, Instant, Interval};

use crate::account::Account;
use crate::connection::{decode, encode, Connection, Lost, Packet, PROTOBUF};
use crate::login::{log_off, name, result, Login, Refusal};
use crate::proto::{
    emsg, gcmsg, ConnectionStatus, Empty, FindSourceTvGames, GamePlayed, GamesPlayed, GcEnvelope,
    Header, LoggedOff, PersonaState, RequestFriendData, NO_JOB,
};
use crate::watchdog::{retry_delay, Action, Event, Watchdog};

const DOTA: u32 = 570;
const TICK: Duration = Duration::from_secs(15);
const RECONNECT_AFTER: Duration = Duration::from_secs(1);
/// The first two hellos after a launch, and then one every six seconds.
const FIRST_HELLO_AFTER: Duration = Duration::from_secs(1);
const SECOND_HELLO_AFTER: Duration = Duration::from_secs(5);
const HELLO_EVERY: Duration = Duration::from_secs(6);
const HELLOS_BEFORE_TIMEOUT: u32 = 10;
/// Everything the Node library asks for about a person.
const PERSONA_FLAGS: u32 = 0x7fff;
const PAGES_WAITING: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Link {
    Down,
    /// The connection to Steam dropped while the Game Coordinator was ready. Requests are still
    /// taken, because saved cards can answer many of them.
    Reconnecting,
    Ready,
}

/// Why the session ended for good.
#[derive(Debug, PartialEq)]
pub enum Stop {
    /// The process has to be restarted.
    GaveUp,
    LoggedOff,
}

type Names = HashMap<u64, Option<String>>;

enum Command {
    Send { kind: u32, body: Vec<u8>, answer: Option<oneshot::Sender<Bytes>> },
    Names { steam_ids: Vec<u64>, answer: oneshot::Sender<Names> },
    LogOff,
}

/// Talks to the session from other tasks.
#[derive(Clone)]
pub struct Steam {
    commands: mpsc::UnboundedSender<Command>,
    link: watch::Receiver<Link>,
    pages: broadcast::Sender<Bytes>,
}

impl Steam {
    pub fn link(&self) -> Link {
        *self.link.borrow()
    }

    pub fn watch(&self) -> watch::Receiver<Link> {
        self.link.clone()
    }

    /// Asks the Game Coordinator. `None` if it is not ready or goes away before it answers.
    pub async fn ask<A: Message + Default>(&self, kind: u32, request: &impl Message) -> Option<A> {
        let (answer, receive) = oneshot::channel();
        self.send(kind, request, Some(answer));
        A::decode(receive.await.ok()?).ok()
    }

    /// The answers have no job, so they arrive in `source_tv_pages`.
    pub fn request_source_tv_page(&self, start_game: u32) {
        let request = FindSourceTvGames {
            search_key: Some(String::new()),
            league_id: Some(0),
            hero_id: Some(0),
            start_game: Some(start_game),
            game_list_index: Some(0),
        };
        self.send(gcmsg::FIND_SOURCE_TV_GAMES, &request, None);
    }

    pub fn source_tv_pages(&self) -> broadcast::Receiver<Bytes> {
        self.pages.subscribe()
    }

    /// Looks up the names of accounts. `None` if the connection is lost before all are known.
    pub async fn names(&self, steam_ids: Vec<u64>) -> Option<Names> {
        let (answer, receive) = oneshot::channel();
        let _ = self.commands.send(Command::Names { steam_ids, answer });
        receive.await.ok()
    }

    pub fn log_off(&self) {
        let _ = self.commands.send(Command::LogOff);
    }

    fn send(&self, kind: u32, body: &impl Message, answer: Option<oneshot::Sender<Bytes>>) {
        // Without a session the answer is dropped, which the caller notices.
        let _ = self.commands.send(Command::Send { kind, body: body.encode_to_vec(), answer });
    }
}

pub struct Session {
    login: Login,
    keeper: Keeper,
}

/// What goes on whether or not there is a connection.
struct Keeper {
    account: Arc<Account>,
    production: bool,
    commands: mpsc::UnboundedReceiver<Command>,
    link: watch::Sender<Link>,
    pages: broadcast::Sender<Bytes>,
    watchdog: Watchdog,
    ticks: Interval,
}

enum Ended {
    Lost(i32),
    Refused(Refusal),
    Stopped(Stop),
}

impl From<Lost> for Ended {
    fn from(_: Lost) -> Self {
        Self::Lost(result::NO_CONNECTION)
    }
}

impl From<Stop> for Ended {
    fn from(stop: Stop) -> Self {
        Self::Stopped(stop)
    }
}

impl Session {
    pub fn new(
        account: Account,
        http: reqwest::Client,
        api: String,
        production: bool,
    ) -> (Self, Steam) {
        let account = Arc::new(account);
        let (send_command, commands) = mpsc::unbounded_channel();
        let (link, watch_link) = watch::channel(Link::Down);
        let (pages, _) = broadcast::channel(PAGES_WAITING);
        let steam = Steam { commands: send_command, link: watch_link, pages: pages.clone() };
        let keeper = Keeper {
            account: Arc::clone(&account),
            production,
            commands,
            link,
            pages,
            watchdog: Watchdog::new(Instant::now()),
            ticks: interval(TICK),
        };
        (Self { login: Login::new(account, http, api), keeper }, steam)
    }

    /// Stays logged on until told to stop. Never opens a second connection next to the first.
    pub async fn run(self) -> Stop {
        let Self { mut login, mut keeper } = self;
        match keep_logged_on(&mut login, &mut keeper).await {
            Err(stop) => stop,
        }
    }
}

async fn keep_logged_on(login: &mut Login, keeper: &mut Keeper) -> Result<Infallible, Stop> {
    let mut refusals = 0;
    loop {
        let ended = match keeper.meanwhile(login.open()).await? {
            Ok((connection, heartbeat)) => {
                refusals = 0;
                match keeper.session(connection, heartbeat, login).await {
                    Err(ended) => ended,
                }
            }
            Err(refusal) => Ended::Refused(refusal),
        };
        let wait = match ended {
            Ended::Stopped(stop) => return Err(stop),
            Ended::Lost(result) => {
                let fields = json!({ "eresult": result, "msg": name(result) });
                log::info("[STEAM] Disconnected from Steam.", fields);
                RECONNECT_AFTER
            }
            Ended::Refused(Refusal::NeedsCode { by_email }) => {
                log::warn("[STEAM] Steam Guard needs a code", json!({ "byEmail": by_email }));
                let code = keeper.meanwhile(read_code(by_email)).await?;
                login.set_guard_code(code);
                Duration::ZERO
            }
            Ended::Refused(Refusal::Refused { result, message }) => {
                let fields = json!({ "eresult": result, "message": message });
                log::info("[STEAM] steam error", fields);
                if result == result::INVALID_PASSWORD {
                    keeper.account.forget_token();
                }
                login.forget_identity();
                if !keeper.production {
                    return Err(keeper.idle().await);
                }
                refusals += 1;
                let delay = retry_delay(refusals, fastrand::f64());
                let fields = json!({ "attempt": refusals, "delayMs": delay.as_millis() as u64 });
                log::info("[STEAM] scheduling steam re-logon", fields);
                delay
            }
        };
        keeper.disconnected()?;
        keeper.meanwhile(sleep(wait)).await?;
    }
}

impl Keeper {
    /// Returns why the session with the Game Coordinator should be started again, if it should.
    fn feed(&mut self, event: Event) -> Result<Option<String>, Stop> {
        let action = self.watchdog.step(event, Instant::now());
        self.account.save_health(self.watchdog.is_ready());
        match action {
            Action::Nothing => Ok(None),
            Action::Relaunch(reason) => Ok(Some(reason)),
            Action::Exit(reason) => {
                let message = "[STEAM] GC unrecoverable; exiting for clean restart";
                log::error(message, json!({ "reason": reason }));
                Err(Stop::GaveUp)
            }
        }
    }

    fn disconnected(&mut self) -> Result<(), Stop> {
        self.link.send_if_modified(|link| {
            let was_ready = *link == Link::Ready;
            if was_ready {
                *link = Link::Reconnecting;
            }
            was_ready
        });
        self.feed(Event::Disconnected).map(drop)
    }

    /// Does something that takes a while without a connection. Requests fail right away.
    async fn meanwhile<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Stop> {
        let mut work = pin!(work);
        loop {
            tokio::select! {
                done = &mut work => return Ok(done),
                _ = self.ticks.tick() => { self.feed(Event::Tick)?; }
                command = self.commands.recv() => {
                    if matches!(command, Some(Command::LogOff) | None) {
                        return Err(Stop::LoggedOff);
                    }
                }
            }
        }
    }

    /// In development a refused logon is not tried again.
    async fn idle(&mut self) -> Stop {
        self.link.send_replace(Link::Down);
        while !matches!(self.commands.recv().await, Some(Command::LogOff) | None) {}
        Stop::LoggedOff
    }

    async fn session(
        &mut self,
        mut connection: Connection,
        heartbeat: Duration,
        login: &mut Login,
    ) -> Result<Infallible, Ended> {
        let steam_id = connection.steam_id.to_string();
        log::info("[STEAM] Logged on.", json!({ "steamID": steam_id }));
        self.feed(Event::LoggedOn)?;
        let mut gc = Coordinator::default();
        gc.launch(&mut connection).await?;
        let renewal = login.renew_token(&mut connection).await?;
        let mut heartbeats = interval_at(Instant::now() + heartbeat, heartbeat);
        let mut lookups = Vec::new();
        loop {
            let next_hello = gc.next_hello;
            tokio::select! {
                packet = connection.next() => {
                    let packet = packet?;
                    match packet.kind {
                        emsg::FROM_GC => self.receive(packet.body, &mut gc, &mut connection).await?,
                        emsg::PERSONA_STATE => add_names(&mut lookups, packet.body),
                        emsg::SERVICE_METHOD_RESPONSE => {
                            if renewal.is_some() && packet.header.target_job == renewal {
                                login.token_renewed(packet);
                            }
                        }
                        emsg::LOGGED_OFF => return Err(logged_off(&packet)),
                        _ => {}
                    }
                }
                _ = heartbeats.tick() => connection.send(emsg::HEARTBEAT, &Empty {}).await?,
                _ = self.ticks.tick() => {
                    if let Some(reason) = self.feed(Event::Tick)? {
                        gc.relaunch(&mut connection, reason).await?;
                    }
                }
                () = sleep_until(next_hello.unwrap_or_else(Instant::now)), if next_hello.is_some() => {
                    if gc.hellos > HELLOS_BEFORE_TIMEOUT {
                        gc.hellos = 0;
                        log::info("[STEAM] hello time out!", json!({}));
                        if let Some(reason) = self.feed(Event::HelloTimeout)? {
                            gc.relaunch(&mut connection, reason).await?;
                        }
                    }
                    gc.say_hello(&mut connection).await?;
                }
                command = self.commands.recv() => match command {
                    Some(Command::Send { kind, body, answer }) => {
                        if gc.ready {
                            gc.request(&mut connection, kind, &body, answer).await?;
                        }
                    }
                    Some(Command::Names { steam_ids, answer }) => {
                        let request = RequestFriendData {
                            flags: Some(PERSONA_FLAGS),
                            friends: steam_ids.clone(),
                        };
                        connection.send(emsg::REQUEST_FRIEND_DATA, &request).await?;
                        lookups.retain(|lookup: &Lookup| !lookup.answer.is_closed());
                        lookups.push(Lookup { missing: steam_ids, names: Names::new(), answer });
                    }
                    Some(Command::LogOff) | None => {
                        play(&mut connection, &[]).await?;
                        log_off(&mut connection).await?;
                        return Err(Stop::LoggedOff.into());
                    }
                }
            }
        }
    }

    /// Handles a message from the Game Coordinator.
    async fn receive(
        &mut self,
        body: Bytes,
        gc: &mut Coordinator,
        connection: &mut Connection,
    ) -> Result<(), Ended> {
        let envelope = GcEnvelope::decode(body).unwrap_or_default();
        if envelope.app_id != Some(DOTA) {
            return Ok(());
        }
        let Some(Packet { kind, header, body }) = envelope.payload.and_then(decode) else {
            return Ok(());
        };
        if let Some(answer) = header.target_job.and_then(|job| gc.jobs.remove(&job)) {
            let _ = answer.send(body);
            return Ok(());
        }
        let session = match kind {
            gcmsg::WELCOME => true,
            gcmsg::CONNECTION_STATUS => {
                ConnectionStatus::decode(body).unwrap_or_default().status() == 0
            }
            gcmsg::SOURCE_TV_GAMES => {
                // Nobody listens between two polls.
                let _ = self.pages.send(body);
                return Ok(());
            }
            _ => return Ok(()),
        };
        // The status can repeat what is already known.
        if session && (kind == gcmsg::WELCOME || !gc.ready) {
            gc.ready = true;
            gc.next_hello = None;
            gc.relaunched = false;
            self.feed(Event::Ready)?;
            self.link.send_replace(Link::Ready);
            log::info("[SERVER] Connected to dota game server", json!({}));
        } else if !session && gc.ready {
            log::info("[STEAM] disconnected from dota game coordinator", json!({}));
            log::info("[SERVER] Disconnected from dota game server", json!({}));
            gc.ready = false;
            gc.relaunched = false;
            self.link.send_replace(Link::Down);
            if let Some(reason) = self.feed(Event::Unready)? {
                gc.relaunch(connection, reason).await?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Coordinator {
    ready: bool,
    /// Set while it has not answered yet.
    next_hello: Option<Instant>,
    hellos: u32,
    /// Starting again only helps once. After that the hellos go on until it answers.
    relaunched: bool,
    last_job: u64,
    jobs: HashMap<u64, oneshot::Sender<Bytes>>,
}

impl Coordinator {
    async fn launch(&mut self, connection: &mut Connection) -> Result<(), Lost> {
        self.hellos = 0;
        self.next_hello = Some(Instant::now() + FIRST_HELLO_AFTER);
        play(connection, &[DOTA]).await
    }

    async fn relaunch(&mut self, connection: &mut Connection, reason: String) -> Result<(), Lost> {
        if self.relaunched {
            return Ok(());
        }
        self.relaunched = true;
        log::info("[STEAM] relaunching GC", json!({ "reason": reason }));
        play(connection, &[]).await?;
        self.launch(connection).await
    }

    async fn say_hello(&mut self, connection: &mut Connection) -> Result<(), Lost> {
        let wait = if self.hellos == 0 { SECOND_HELLO_AFTER } else { HELLO_EVERY };
        self.hellos += 1;
        self.next_hello = Some(Instant::now() + wait);
        send_to_gc(connection, gcmsg::HELLO, NO_JOB, &[]).await
    }

    async fn request(
        &mut self,
        connection: &mut Connection,
        kind: u32,
        body: &[u8],
        answer: Option<oneshot::Sender<Bytes>>,
    ) -> Result<(), Lost> {
        let job = match answer {
            None => NO_JOB,
            Some(answer) => {
                self.jobs.retain(|_, other| !other.is_closed());
                self.last_job += 1;
                self.jobs.insert(self.last_job, answer);
                self.last_job
            }
        };
        send_to_gc(connection, kind, job, body).await
    }
}

async fn play(connection: &mut Connection, games: &[u32]) -> Result<(), Lost> {
    let game = |id: &u32| GamePlayed { game_id: Some(u64::from(*id)) };
    let playing = GamesPlayed { games: games.iter().map(game).collect() };
    connection.send(emsg::GAMES_PLAYED, &playing).await
}

async fn send_to_gc(
    connection: &mut Connection,
    kind: u32,
    job: u64,
    body: &[u8],
) -> Result<(), Lost> {
    let header = Header { source_job: Some(job), ..Header::default() };
    let envelope = GcEnvelope {
        app_id: Some(DOTA),
        kind: Some(kind | PROTOBUF),
        payload: Some(encode(kind, &header, body).into()),
    };
    let header = Header { routing_app_id: Some(DOTA), ..Header::default() };
    connection.send_with(emsg::TO_GC, header, &envelope).await
}

fn logged_off(packet: &Packet) -> Ended {
    match LoggedOff::decode(packet.body.clone()).unwrap_or_default().result() {
        result @ (0
        | result::FAIL
        | result::NO_CONNECTION
        | result::SERVICE_UNAVAILABLE
        | result::TRY_ANOTHER_SERVER) => Ended::Lost(result),
        result => Ended::Refused(Refusal::from_result(result)),
    }
}

struct Lookup {
    missing: Vec<u64>,
    names: Names,
    answer: oneshot::Sender<Names>,
}

/// The answers can arrive in several messages, between others that nobody asked for.
fn add_names(lookups: &mut Vec<Lookup>, body: Bytes) {
    if lookups.is_empty() {
        return;
    }
    for persona in PersonaState::decode(body).unwrap_or_default().friends {
        for lookup in lookups.iter_mut() {
            if let Some(at) = lookup.missing.iter().position(|id| *id == persona.steam_id()) {
                lookup.names.insert(lookup.missing.swap_remove(at), persona.name.clone());
            }
        }
    }
    for done in lookups.extract_if(.., |lookup| lookup.missing.is_empty()) {
        let _ = done.answer.send(done.names);
    }
}

/// Only works with a terminal attached. In production this waits until the watchdog gives up,
/// which spaces out the logons.
async fn read_code(by_email: bool) -> String {
    let read = tokio::task::spawn_blocking(move || {
        print!("Steam Guard{} Code: ", if by_email { "" } else { " App" });
        let _ = io::stdout().flush();
        let mut line = String::new();
        let _ = io::stdin().lock().read_line(&mut line);
        line.trim().to_owned()
    });
    match read.await {
        Ok(code) if !code.is_empty() => code,
        _ => std::future::pending().await,
    }
}
