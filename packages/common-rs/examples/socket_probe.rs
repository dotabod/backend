//! Connects to the Socket.IO server at the address in the first argument, for
//! `rust-socket-client.test.ts`. Reports what it receives back to that server.

use std::time::Duration;

use dotabod_common::socket_client::{Incoming, SocketClient};
use serde_json::{json, Value};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let address = std::env::args().nth(1).expect("an address");
    let (client, mut incoming) = SocketClient::connect(&address);
    // Sent before the connection is open.
    client.emit("early", [json!("Борис")]);
    while let Some(message) = incoming.recv().await {
        let Incoming::Event { name, args } = message else { continue };
        if name == "ask" {
            let client = client.clone();
            tokio::spawn(async move {
                let within = Duration::from_millis(300);
                let answer = client.request("question", args, within).await;
                let answer = answer.unwrap_or_else(|error| json!({ "error": error.to_string() }));
                client.emit("answer", [answer]);
            });
        } else {
            client.emit("echo", std::iter::once(Value::from(name)).chain(args));
        }
    }
}
