//! The Socket.IO server with a fixed conduit, for `rust-events-server.test.ts`. Prints its port.

use std::sync::Arc;

use dotabod_common::database::Database;
use dotabod_common::twitch::{Config, Twitch};
use dotabod_twitch_events::{sockets, Events};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // Nothing answers there, and nothing in the test needs it.
    let nowhere = "http://127.0.0.1:1";
    let database = Arc::new(Database::new(nowhere, "secret").expect("a valid secret"));
    let config = Config { conduit_id: Some("conduit-1".to_owned()), ..Config::from_env() };
    let twitch = Twitch::new(config, Arc::clone(&database)).expect("a working TLS setup");
    let app = sockets::router(Arc::new(Events::new(database, twitch, 1)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    println!("{}", listener.local_addr().expect("an address").port());
    axum::serve(listener, app).await.expect("a running server");
}
