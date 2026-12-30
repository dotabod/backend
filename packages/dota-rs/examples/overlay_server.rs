//! An overlay server with one made-up streamer, for `rust-overlay.test.ts`. Prints its port.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use dotabod_dota::accounts::Who;
use dotabod_dota::overlay_socket::{router, Client, Overlays, Service, Window};
use serde_json::{json, Value};

struct Fake {
    overlays: Overlays,
    seen: AtomicU64,
}

impl Service for Fake {
    async fn find(&self, who: Who<'_>) -> Option<Client> {
        matches!(who, Who::Token("token") | Who::TwitchId("7"))
            .then(|| Client { token: "token".to_owned(), twitch_id: "7".to_owned() })
    }

    fn overlay_seen(&self, _token: &str) {
        self.seen.fetch_add(1, Ordering::Relaxed);
    }

    async fn overlay_connected(&self, token: &str) {
        let overlays = &self.overlays;
        overlays.send(token, "block", &json!({ "type": "playing" }));
        overlays.send(token, "notable-players", &json!([]));
        let record = (json!([{ "win": 1 }]), Value::Null, 30);
        overlays.send(token, "update-wl", &record);
        overlays.send_record("7", &record);
    }

    async fn win_loss(&self, _token: &str, window: Window) -> Option<Value> {
        Some(json!({ "days": window.days, "seen": self.seen.load(Ordering::Relaxed) }))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let (overlays, server) = Overlays::new();
    let app = router(Arc::new(Fake { overlays, seen: AtomicU64::new(0) }), server);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    println!("{}", listener.local_addr().expect("an address").port());
    axum::serve(listener, app).await.expect("a running server");
}
