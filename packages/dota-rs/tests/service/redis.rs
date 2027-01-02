//! A small Redis that can drop connections or stop answering, and tests of the client with it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dotabod_dota::store::{Store, Timing};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::time::{sleep, timeout};

pub const TIMING: Timing = Timing {
    ping_every: Duration::from_millis(50),
    reply_within: Duration::from_millis(200),
    retry_after: Duration::from_millis(20),
};

pub struct FakeRedis {
    pub data: Mutex<HashMap<String, String>>,
    pub commands: AtomicUsize,
    /// The members of the only sorted set.
    pub timed: Mutex<Vec<String>>,
    /// Commands on keys that contain one of these fail.
    pub rejected: Mutex<Vec<&'static str>>,
    drop_all: broadcast::Sender<()>,
    hanging: AtomicBool,
    refusing: AtomicBool,
}

impl FakeRedis {
    pub async fn start() -> (Arc<Self>, Arc<Store>) {
        let (redis, url) = Self::listen().await;
        let store = Store::connect(&url, TIMING).await.unwrap();
        (redis, store)
    }

    pub async fn listen() -> (Arc<Self>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        (Self::serve_on(listener), url)
    }

    fn serve_on(listener: TcpListener) -> Arc<Self> {
        let redis = Arc::new(Self {
            data: Mutex::default(),
            commands: AtomicUsize::new(0),
            timed: Mutex::default(),
            rejected: Mutex::default(),
            drop_all: broadcast::channel(1).0,
            hanging: AtomicBool::new(false),
            refusing: AtomicBool::new(false),
        });
        let server = Arc::clone(&redis);
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                if server.refusing.load(Ordering::Relaxed) {
                    continue;
                }
                let (server, mut dropped) = (Arc::clone(&server), server.drop_all.subscribe());
                tokio::spawn(async move {
                    tokio::select! {
                        _ = server.serve(socket) => {}
                        _ = dropped.recv() => {}
                    }
                });
            }
        });
        redis
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.data.lock().unwrap().get(key).cloned()
    }

    /// Drops all connections and accepts no new ones.
    pub async fn stop(&self, store: &Store) {
        self.refusing.store(true, Ordering::Relaxed);
        let _ = self.drop_all.send(());
        wait_until(store, false).await;
    }

    pub async fn resume(&self, store: &Store) {
        self.refusing.store(false, Ordering::Relaxed);
        wait_until(store, true).await;
    }

    async fn serve(&self, socket: TcpStream) -> std::io::Result<()> {
        // Like the real server. Otherwise a second reply waits 40 ms for the first one.
        socket.set_nodelay(true)?;
        let mut socket = BufReader::new(socket);
        let mut queued: Option<Vec<String>> = None;
        loop {
            let args = read_command(&mut socket).await?;
            if args[0] != "PING" {
                self.commands.fetch_add(1, Ordering::Relaxed);
            }
            if self.hanging.load(Ordering::Relaxed) {
                continue;
            }
            let reply = match (args[0].to_uppercase().as_str(), &mut queued) {
                ("MULTI", _) => {
                    queued = Some(Vec::new());
                    "+OK\r\n".to_owned()
                }
                ("EXEC", _) => {
                    let replies = queued.take().unwrap_or_default();
                    format!("*{}\r\n{}", replies.len(), replies.concat())
                }
                (_, Some(replies)) => {
                    replies.push(self.answer(&args));
                    "+QUEUED\r\n".to_owned()
                }
                (_, None) => self.answer(&args),
            };
            socket.write_all(reply.as_bytes()).await?;
        }
    }

    fn answer(&self, args: &[String]) -> String {
        let is_rejected =
            |key: &String| self.rejected.lock().unwrap().iter().any(|part| key.contains(part));
        if args.get(1).is_some_and(is_rejected) {
            return "-ERR rejected by test\r\n".to_owned();
        }
        let bulk = |value: Option<&String>| match value {
            Some(value) => format!("${}\r\n{value}\r\n", value.len()),
            None => "$-1\r\n".to_owned(),
        };
        let mut data = self.data.lock().unwrap();
        match args[0].to_uppercase().as_str() {
            "GET" | "JSON.GET" => bulk(data.get(&args[1])),
            "MGET" => {
                let values: String = args[1..].iter().map(|key| bulk(data.get(key))).collect();
                format!("*{}\r\n{values}", args.len() - 1)
            }
            "ZADD" => {
                self.timed.lock().unwrap().push(args[3].clone());
                ":1\r\n".to_owned()
            }
            "ZREM" => {
                let mut timed = self.timed.lock().unwrap();
                let before = timed.len();
                timed.retain(|member| *member != args[2]);
                format!(":{}\r\n", before - timed.len())
            }
            "ZRANGEBYSCORE" => {
                let timed = self.timed.lock().unwrap();
                let members: String = timed.iter().map(|member| bulk(Some(member))).collect();
                format!("*{}\r\n{members}", timed.len())
            }
            "SET" | "SETEX" | "JSON.SET" => {
                data.insert(args[1].clone(), args[args.len() - 1].clone());
                "+OK\r\n".to_owned()
            }
            // Everything in one page, with a cursor of 0 for the end.
            "SCAN" => {
                let prefix = args[3].trim_end_matches('*');
                let keys: Vec<_> = data.keys().filter(|key| key.starts_with(prefix)).collect();
                let list: String =
                    keys.iter().map(|key| format!("${}\r\n{key}\r\n", key.len())).collect();
                format!("*2\r\n$1\r\n0\r\n*{}\r\n{list}", keys.len())
            }
            "DEL" => format!(":{}\r\n", u8::from(data.remove(&args[1]).is_some())),
            _ => "+OK\r\n".to_owned(),
        }
    }
}

async fn read_command(socket: &mut BufReader<TcpStream>) -> std::io::Result<Vec<String>> {
    let count = read_length(socket).await?;
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        let mut bytes = vec![0; read_length(socket).await? + 2];
        socket.read_exact(&mut bytes).await?;
        bytes.truncate(bytes.len() - 2);
        args.push(String::from_utf8(bytes).unwrap());
    }
    Ok(args)
}

async fn read_length(socket: &mut BufReader<TcpStream>) -> std::io::Result<usize> {
    let mut line = String::new();
    if socket.read_line(&mut line).await? == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(line[1..].trim_end().parse().unwrap())
}

async fn wait_until(store: &Store, ready: bool) {
    let change = async {
        while store.is_ready() != ready {
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(5), change).await.expect("the connection state to change");
}

#[tokio::test]
async fn stores_and_deletes_values() {
    let (_redis, store) = FakeRedis::start().await;
    store.set("a:matchId", "7").await.unwrap();
    store.set_for("a:reminded", 60, "1").await.unwrap();
    store.set_json("a:roshan", &json!({ "count": 2 })).await.unwrap();
    assert_eq!(store.get_number("a:matchId").await.unwrap(), Some(7.0));
    assert_eq!(store.get_json("a:roshan").await.unwrap(), Some(json!({ "count": 2 })));
    store.delete(&["a:matchId".to_owned(), "a:roshan".to_owned()]).await.unwrap();
    assert_eq!(store.get("a:matchId").await.unwrap(), None);
    assert_eq!(store.get_json("a:roshan").await.unwrap(), None);
    assert_eq!(store.get("a:reminded").await.unwrap().as_deref(), Some("1"));
}

#[tokio::test]
async fn fails_at_once_during_an_outage_and_then_recovers() {
    let (redis, store) = FakeRedis::start().await;
    store.set("key", "kept").await.unwrap();
    redis.refusing.store(true, Ordering::Relaxed);
    redis.drop_all.send(()).unwrap();
    wait_until(&store, false).await;

    let started = Instant::now();
    for _ in 0..1000 {
        assert!(store.get("key").await.is_err());
    }
    assert!(started.elapsed() < TIMING.reply_within);

    redis.refusing.store(false, Ordering::Relaxed);
    wait_until(&store, true).await;
    assert_eq!(store.get("key").await.unwrap().as_deref(), Some("kept"));
}

#[tokio::test]
async fn starts_without_redis_and_connects_later() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let store = Store::connect(&format!("redis://{address}"), TIMING).await.unwrap();
    assert!(!store.is_ready());
    let listener = TcpListener::bind(address).await.unwrap();
    FakeRedis::serve_on(listener);
    wait_until(&store, true).await;
}

#[tokio::test]
async fn replaces_a_connection_that_stops_answering() {
    let (redis, store) = FakeRedis::start().await;
    redis.hanging.store(true, Ordering::Relaxed);
    assert!(store.get("key").await.is_err());
    wait_until(&store, false).await;
    redis.hanging.store(false, Ordering::Relaxed);
    wait_until(&store, true).await;
    assert_eq!(store.get("key").await.unwrap(), None);
}
