//! Runs the service against a server that plays Steam. Unless a test starts the real program, the
//! clock is paused: it jumps to the next timer when nothing else is left to do.

mod answers;
mod fake;
mod mongo;
mod node;
mod process;
mod session;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::serve::ListenerExt;
use dotabod_common::socket_client::{Incoming, SocketClient};
use dotabod_steam::{build, Account, Config, Environment, Link, Steam, Stop};
use fake::World;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::{spawn_blocking, JoinHandle};
use tokio::time::sleep;

/// Longer than the service itself waits for anything.
const PATIENCE: Duration = Duration::from_secs(60);
/// How far the clock can jump before the sockets are looked at again. A request takes about ten
/// such looks to get through.
const JUMP: Duration = Duration::from_millis(5);

pub struct Service {
    pub world: fake::Shared,
    pub database: mongo::Shared,
    pub steam: Steam,
    pub session: JoinHandle<Stop>,
    pub client: SocketClient,
    pub events: mpsc::UnboundedReceiver<Incoming>,
    pub folder: Folder,
}

/// A folder of its own for each test, removed at the end.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn create() -> Self {
        static LAST: AtomicU32 = AtomicU32::new(0);
        let number = LAST.fetch_add(1, Ordering::Relaxed);
        let folder = format!("steam-service-{}-{number}", std::process::id());
        let folder = std::env::temp_dir().join(folder);
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    pub fn read(&self, file: &str) -> Option<String> {
        fs::read_to_string(self.0.join(file)).ok()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The paused clock takes data on its way through a socket for idleness. It stands still while a
/// blocking task runs, though, and the sockets are served in the meantime.
async fn run_clock() {
    loop {
        spawn_blocking(|| ()).await.unwrap();
        sleep(JUMP).await;
    }
}

/// Starts with a saved token.
pub async fn start(environment: Environment, world: World) -> Service {
    let folder = Folder::create();
    fs::write(folder.0.join("refresh_token"), node::token("saved")).unwrap();
    start_in(folder, environment, world).await
}

pub async fn start_in(folder: Folder, environment: Environment, world: World) -> Service {
    tokio::spawn(run_clock());
    let (world, database) = (Arc::new(world.into()), mongo::Shared::default());
    let (server, session, steam) = build(Config {
        account: Account {
            name: Some("BotName|other".to_owned()),
            password: Some("hunter2|other".to_owned()),
            refresh_token: None,
            folder: folder.0.clone(),
        },
        environment,
        api: fake::start(&world).await,
        api_key: Some("K".to_owned()),
        mongo: Some(mongo::start(&database).await),
        version: Some("abc123".to_owned()),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("ws://{}", listener.local_addr().unwrap());
    let listener = listener.tap_io(|stream| stream.set_nodelay(true).unwrap());
    tokio::spawn(async move { axum::serve(listener, server).await });
    let session = tokio::spawn(session.run());
    let (client, mut events) = SocketClient::connect(&address);
    assert_eq!(events.recv().await, Some(Incoming::Connected));
    Service { world, database, steam, session, client, events, folder }
}

impl Service {
    pub async fn reach(&self, link: Link) {
        self.steam.watch().wait_for(|current| *current == link).await.unwrap();
    }

    pub async fn until(&self, what: &str, is_done: impl Fn(&World) -> bool) {
        fake::until(&self.world, what, is_done).await;
    }

    /// Returns `[error, result]`.
    pub async fn ask(&self, name: &str, args: &[Value]) -> Value {
        self.client.ask(name, args.to_vec(), PATIENCE).await.unwrap().into()
    }

    pub async fn log_off(self) -> Folder {
        self.steam.log_off();
        assert_eq!(self.session.await.unwrap(), Stop::LoggedOff);
        self.folder
    }
}

/// What a request is answered with if it fails.
pub fn failed(error: &str) -> Value {
    json!([error, null])
}
