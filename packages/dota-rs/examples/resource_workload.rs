//! The Rust side of `packages/dota/src/__tests__/resource-workload.ts`, driven by the same
//! client. Covers a packet up to the point where handlers would run. Reports CPU per packet and
//! resident memory. Linux only.

use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use axum::routing::get;
use dotabod_dota::changes::EventIndex;
use dotabod_dota::error::Error;
use dotabod_dota::http::{router, Reply, Site};
use dotabod_dota::packet::{get_str, Object};
use dotabod_dota::session::Session;
use serde_json::{json, Value};

const PACKETS: u64 = 6000;

struct Bench {
    index: EventIndex,
    sessions: Mutex<HashMap<String, Session>>,
    changes: AtomicU64,
    packets: AtomicU64,
}

impl Bench {
    fn reset(&self) -> (u64, u64) {
        (self.packets.swap(0, Ordering::Relaxed), self.changes.swap(0, Ordering::Relaxed))
    }
}

impl Site for Bench {
    async fn packet(&self, packet: Object) -> Reply {
        let token = get_str(&packet, &["auth", "token"]).unwrap_or_default().to_owned();
        let tick = {
            let mut sessions = self.sessions.lock().unwrap();
            let Some(session) = sessions.get_mut(&token) else {
                return Reply { body: "{}", hold: true };
            };
            session.receive(packet, Instant::now(), false)
        };
        let Some(tick) = tick else {
            return Reply { body: "{}", hold: true };
        };
        let changes = tick.events(&self.index).len() as u64;
        self.changes.fetch_add(changes, Ordering::Relaxed);
        self.packets.fetch_add(1, Ordering::Relaxed);
        Reply { body: "{}", hold: false }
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
    // The remaining 100 tokens of the client are unknown.
    let sessions = (0..400).map(|i| (i.to_string(), Session::new(i < 145))).collect();
    let bench = Arc::new(Bench {
        index: EventIndex::new(["hero:alive"]),
        sessions: Mutex::new(sessions),
        changes: AtomicU64::new(0),
        packets: AtomicU64::new(0),
    });
    let app = router(Arc::clone(&bench));
    let started = Arc::new(AtomicU64::new(0));
    let result = Arc::new(Mutex::new(json!(null)));
    let start = {
        let (bench, started) = (Arc::clone(&bench), Arc::clone(&started));
        get(move || async move {
            bench.reset();
            started.store(cpu_nanos(), Ordering::Relaxed);
            "ok"
        })
    };
    let stop = {
        let (bench, result) = (Arc::clone(&bench), Arc::clone(&result));
        get(move || async move {
            let nanos = cpu_nanos() - started.load(Ordering::Relaxed);
            let (packets, changes) = bench.reset();
            assert_eq!(packets, PACKETS);
            let cpu = nanos as f64 / 1000.0 / PACKETS as f64;
            *result.lock().unwrap() =
                json!({ "cpu": cpu, "output": changes, "rss": resident_bytes() });
            "ok"
        })
    };
    let pending = {
        let (bench, result) = (Arc::clone(&bench), Arc::clone(&result));
        get(move || async move {
            let held = bench
                .sessions
                .lock()
                .unwrap()
                .values()
                .filter(|session| session.has_pending())
                .count();
            assert_eq!(held, 255);
            assert_eq!(bench.reset().0, 145);
            result.lock().unwrap()["pending"] = json!(resident_bytes());
            "ok"
        })
    };
    let finish = get(move || async move {
        if result.lock().unwrap()["pending"].is_number() {
            for i in 145..400 {
                let mut sessions = bench.sessions.lock().unwrap();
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
