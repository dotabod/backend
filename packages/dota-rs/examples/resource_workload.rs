//! The Rust side of `packages/dota/src/__tests__/resource-workload.ts`, driven by the same
//! client. Reports CPU per packet and resident memory. Linux only.

use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::routing::get;
use dotabod_dota::blocked_tokens::BlockedTokens;
use dotabod_dota::changes::{Event, EventIndex};
use dotabod_dota::error::Error;
use dotabod_dota::http::{router, Reply, Site};
use dotabod_dota::ingress::{Gateway, Handler, Lookup};
use dotabod_dota::ingress_health::IngressHealth;
use dotabod_dota::packet::Object;
use dotabod_dota::session::Session;
use dotabod_dota::store::{Store, Timing};
use serde_json::{json, Value};

const PACKETS: u64 = 6000;

#[derive(Default)]
struct Counter {
    changes: AtomicU64,
    packets: AtomicU64,
}

impl Handler for Counter {
    async fn load(&self, token: &str) -> Lookup {
        panic!("unexpected lookup of {token}")
    }

    fn seen(&self, _token: &str) {}

    fn change(&self, _token: &str, _event: &Event<'_>) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    fn packet(&self, _token: &str, _packet: &Arc<Object>) {
        let packets = self.packets.fetch_add(1, Ordering::Relaxed) + 1;
        assert_eq!(self.changes.load(Ordering::Relaxed), packets);
    }
}

impl Counter {
    fn reset(&self) -> (u64, u64) {
        (self.packets.swap(0, Ordering::Relaxed), self.changes.swap(0, Ordering::Relaxed))
    }
}

struct Bench(Arc<Gateway<Counter>>);

impl Site for Bench {
    async fn packet(&self, packet: Object) -> Reply {
        self.0.accept(packet).await
    }

    async fn twitch_id(&self, _token: &str) -> Option<String> {
        None
    }

    fn resubscribe(&self, _twitch_id: &str) {}

    async fn tooltips(&self, _twitch_id: &str) -> Result<Option<Value>, Error> {
        Ok(None)
    }
}

/// CPU time of every thread, in nanoseconds.
fn cpu_nanos() -> u64 {
    fs::read_dir("/proc/self/task")
        .expect("Linux")
        .map(|task| {
            let path = task.expect("a thread").path().join("schedstat");
            let stat = fs::read_to_string(path).expect("scheduler statistics");
            let nanos = stat.split_whitespace().next().expect("a run time");
            nanos.parse::<u64>().expect("a number")
        })
        .sum()
}

fn resident_bytes() -> u64 {
    let status = fs::read_to_string("/proc/self/status").expect("Linux");
    let line = status.lines().find(|line| line.starts_with("VmRSS:")).expect("resident memory");
    let kib = line.split_whitespace().nth(1).expect("a size");
    kib.parse::<u64>().expect("a number") * 1024
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let index = EventIndex::new(["hero:alive"]);
    // Nothing listens there, so blocks are only kept in memory.
    let store =
        Store::connect("redis://127.0.0.1:1", Timing::default()).await.expect("a valid URL");
    let blocked = Arc::new(BlockedTokens::new(store));
    let health = Arc::new(IngressHealth::new(Instant::now()));
    let gateway = Arc::new(Gateway::new(Counter::default(), blocked, health, index, false));
    for i in 0..500 {
        let token = i.to_string();
        if i >= 400 {
            gateway.blocked.block(&token);
        } else {
            gateway.sessions().insert(token, Session::new(i < 145));
        }
    }

    let app = router(Arc::new(Bench(Arc::clone(&gateway))));
    let started = Arc::new(AtomicU64::new(0));
    let result = Arc::new(Mutex::new(json!(null)));
    let start = {
        let (gateway, started) = (Arc::clone(&gateway), Arc::clone(&started));
        get(move || async move {
            gateway.handler.reset();
            started.store(cpu_nanos(), Ordering::Relaxed);
            "ok"
        })
    };
    let stop = {
        let (gateway, result) = (Arc::clone(&gateway), Arc::clone(&result));
        get(move || async move {
            let nanos = cpu_nanos() - started.load(Ordering::Relaxed);
            let (packets, changes) = gateway.handler.reset();
            assert_eq!(packets, PACKETS);
            let cpu = nanos as f64 / 1000.0 / PACKETS as f64;
            *result.lock().unwrap() =
                json!({ "cpu": cpu, "output": changes, "rss": resident_bytes() });
            "ok"
        })
    };
    let pending = {
        let (gateway, result) = (Arc::clone(&gateway), Arc::clone(&result));
        get(move || async move {
            let held = gateway.sessions().values().filter(|session| session.has_pending()).count();
            assert_eq!(held, 255);
            assert_eq!(gateway.handler.reset().0, 145);
            result.lock().unwrap()["pending"] = json!(resident_bytes());
            "ok"
        })
    };
    let finish = get(move || async move {
        if result.lock().unwrap()["pending"].is_number() {
            for i in 145..400 {
                let mut sessions = gateway.sessions();
                let session = sessions.get_mut(&i.to_string()).expect("an offline streamer");
                session.set_online(true, Instant::now());
                let packet = session.current().expect("the held packet");
                assert_eq!(packet["map"]["clock_time"], i);
                assert_eq!(packet["items"]["slot14"]["cooldown"], 14);
            }
        }
        println!("{}", result.lock().unwrap());
        // Leave time for this reply to go out.
        tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            std::process::exit(0);
        });
        "ok"
    });

    let app = app
        .route("/start", start)
        .route("/stop", stop)
        .route("/pending", pending)
        .route("/finish", finish);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    println!("{}", listener.local_addr().expect("an address").port());
    axum::serve(listener, app).await.expect("a running server");
}
