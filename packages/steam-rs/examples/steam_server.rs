//! The service with a Steam that accepts any login and has one profile card, for
//! `rust-steam-server.test.ts`. Prints its port once it is logged on.

use axum::Router;
use dotabod_steam::proto::{
    emsg, gcmsg, CardItem, CardSlot, Empty, GcEnvelope, Header, LogOnResponse, ProfileCard,
};
use dotabod_steam::{build, decode, encode, Account, Config, Environment, Link};
use futures_util::{SinkExt, StreamExt};
use prost::Message;
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message as Frame;

const DOTA: u32 = 570;
/// For the client, from Steam, and valid until 2033.
const TOKEN: &str = "e30.eyJhdWQiOlsiY2xpZW50Il0sImV4cCI6MjAwMDAwMDAwMCwiaXNzIjoic3RlYW0iLCJzdWIiOiI3NjU2MTE5ODAwMDAwMDAwMSJ9.e30";

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let network = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let endpoint = network.local_addr().expect("an address");
    tokio::spawn(play_steam(network));

    let list = format!(r#""0" {{ "endpoint" "{endpoint}" "type" "websockets" }}"#);
    let web = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let api = format!("http://{}", web.local_addr().expect("an address"));
    tokio::spawn(async move { axum::serve(web, Router::new().fallback(async || list)).await });

    let (server, session, steam) = build(Config {
        account: Account {
            name: None,
            password: None,
            refresh_token: Some(TOKEN.to_owned()),
            folder: std::env::temp_dir().join(format!("steam-server-{}", std::process::id())),
        },
        environment: Environment::Other,
        api,
        api_key: None,
        mongo: None,
        version: Some("abc123".to_owned()),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let port = listener.local_addr().expect("an address").port();
    tokio::spawn(session.run());
    let ready = steam.watch().wait_for(|link| *link == Link::Ready).await.is_ok();
    assert!(ready, "the session ended");
    println!("port {port}");
    axum::serve(listener, server).await.expect("a running server");
}

async fn play_steam(listener: TcpListener) {
    while let Ok((stream, _)) = listener.accept().await {
        let mut socket = accept_async(stream).await.expect("a WebSocket");
        while let Some(Ok(message)) = socket.next().await {
            let Some(packet) = decode(message.into_data()) else { continue };
            let answer = match packet.kind {
                emsg::LOG_ON => {
                    let accepted = LogOnResponse {
                        result: Some(1),
                        heartbeat_seconds: Some(30),
                        ..LogOnResponse::default()
                    };
                    encode(emsg::LOG_ON_RESPONSE, &Header::default(), &accepted.encode_to_vec())
                }
                emsg::TO_GC => match ask_coordinator(&packet.body) {
                    Some(answer) => answer,
                    None => continue,
                },
                _ => continue,
            };
            socket.send(Frame::binary(answer)).await.expect("an open socket");
        }
    }
}

fn ask_coordinator(request: &[u8]) -> Option<Vec<u8>> {
    let request = decode(GcEnvelope::decode(request).ok()?.payload?)?;
    let (kind, answer) = match request.kind {
        gcmsg::HELLO => (gcmsg::WELCOME, Empty {}.encode_to_vec()),
        gcmsg::GET_PROFILE_CARD => (gcmsg::GET_PROFILE_CARD + 1, card().encode_to_vec()),
        _ => return None,
    };
    let header = Header { target_job: request.header.source_job, ..Header::default() };
    let payload = Some(encode(kind, &header, &answer).into());
    let envelope = GcEnvelope { app_id: Some(DOTA), kind: Some(kind), payload };
    Some(encode(emsg::FROM_GC, &Header::default(), &envelope.encode_to_vec()))
}

/// Socket.IO sends the bytes of the item in a message of their own.
fn card() -> ProfileCard {
    let item = CardItem { serialized_item: Some(vec![0, 255, 7]), item_id: Some(u64::MAX) };
    let slot = CardSlot { slot_id: Some(1), item: Some(item), ..CardSlot::default() };
    ProfileCard { slots: vec![slot], rank_tier: Some(80), ..ProfileCard::default() }
}
