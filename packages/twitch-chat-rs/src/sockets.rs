//! The Socket.IO server for dota. Port of `utils/socket-manager.ts` and the handlers in
//! `index.ts`.

use std::env;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use axum::http::Method;
use axum::Router;
use dotabod_common::log;
use serde::{Deserialize, Serialize};
use serde_json::json;
use socketioxide::extract::{AckSender, SocketRef, TryData};
use socketioxide::socket::DisconnectReason;
use socketioxide::SocketIo;
use tower_http::cors::{AllowHeaders, Any, CorsLayer};

use crate::replies::Reply;
use crate::Chat;

const ROOM: &str = "twitch-chat-messages";
const PING_TIMEOUT: Duration = Duration::from_secs(60);
/// A client that hangs loses what does not fit, so this has to last until its ping times out.
/// Only messages that really wait take memory.
const MAX_WAITING: usize = 65_536;

/// Channel, text, message to reply to, command and position in its answer. Dota leaves out the
/// last two when no command is involved.
#[derive(Deserialize)]
struct Say(
    String,
    Option<String>,
    #[serde(default)] Option<String>,
    #[serde(default)] Option<String>,
    #[serde(default)] Option<u32>,
);

#[derive(Deserialize)]
struct Enabled {
    #[serde(rename = "userId")]
    user_id: String,
}

/// Do not serve the router before `attach`. Dota connects the moment the port opens, and a
/// connection without handlers would leave every command unanswered.
pub fn build() -> (Router, SocketIo) {
    let (service, sockets) =
        SocketIo::builder().ping_timeout(PING_TIMEOUT).max_buffer_size(MAX_WAITING).build_svc();
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST])
        .allow_headers(AllowHeaders::mirror_request());
    (Router::new().route_service("/socket.io/", service).layer(cors), sockets)
}

pub fn attach(chat: &Arc<Chat>) {
    let connected_to = Arc::clone(chat);
    chat.sockets.ns("/", move |socket: SocketRef| {
        connected(&connected_to, &socket);
        async {}
    });
}

fn connected(chat: &Arc<Chat>, socket: &SocketRef) {
    log::info(&format!("Found a connection! Socket ID: {}", socket.id), json!({}));
    socket.join(ROOM);
    chat.clients.fetch_add(1, Ordering::Relaxed);
    let on_disconnect = Arc::clone(chat);
    socket.on_disconnect(async move |socket: SocketRef, reason: DisconnectReason| {
        on_disconnect.clients.fetch_sub(1, Ordering::Relaxed);
        let message = format!("Socket disconnected. Socket ID: {}. Reason: {reason}", socket.id);
        log::info(&message, json!({}));
    });

    socket.on("getVersion", async |ack: AckSender| {
        // Fails only if the client is gone.
        let _ = ack.send(&env::var("COMMIT_HASH").ok());
    });

    // Sent when a streamer turns the bot on again.
    let enable = Arc::clone(chat);
    socket.on("clear-disable-cache", async move |TryData(enabled): TryData<Enabled>| {
        if let Ok(Enabled { user_id }) = enabled {
            enable.clear_disabling(&user_id);
        }
    });

    let say = Arc::clone(chat);
    socket.on("say", move |TryData(message): TryData<Say>| {
        // Outside of the future, because only this part runs in the order of the messages.
        match message {
            Ok(Say(channel, text, parent, command, part)) => {
                let text = text.filter(|text| !text.is_empty());
                let text = text.unwrap_or_else(|| "I'm sorry, I can't do that".to_owned());
                say.say(Reply::new(channel, text, parent, command, part.unwrap_or_default()));
            }
            // The error can quote the message.
            Err(_) => log::error("Could not read what to say", json!({})),
        }
        async {}
    });

    let whisper = Arc::clone(chat);
    socket.on("whisper", async move |TryData(message): TryData<(String, String)>| {
        let Ok((user, text)) = message else { return };
        if let Err(error) = whisper.twitch.whisper(&user, &text).await {
            log::error("could not whisper", json!({ "error": error.to_string() }));
        }
    });
}

impl Chat {
    /// Sends to dota. A tuple becomes several arguments.
    pub(crate) async fn emit<T: Serialize>(&self, event: &str, data: &T) {
        // Only fails for a client that is closing or has not read for a long time.
        let _ = self.sockets.to(ROOM).emit(event, data).await;
    }
}
