//! The Socket.IO server for the chat service and dota. Port of `socket-utils.ts`.

use std::env;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::http::Method;
use axum::Router;
use dotabod_common::log;
use serde_json::{json, Value};
use socketioxide::extract::{AckSender, SocketRef, TryData};
use socketioxide::SocketIo;
use tower_http::cors::{AllowHeaders, Any, CorsLayer};

use crate::Events;

/// Serve this only once it is returned. The chat service connects the moment the port opens, and
/// a connection without handlers would leave it without a conduit.
pub fn router(events: Arc<Events>) -> Router {
    let (sockets, io) = SocketIo::new_svc();
    io.ns("/", move |socket: SocketRef| {
        connected(&events, &socket);
        async {}
    });
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST])
        .allow_headers(AllowHeaders::mirror_request());
    Router::new().route_service("/socket.io/", sockets).layer(cors)
}

fn connected(events: &Arc<Events>, socket: &SocketRef) {
    let clients = events.clients.fetch_add(1, Ordering::Relaxed) + 1;
    log::info("[TWITCHEVENTS] client connected", json!({ "clients": clients }));
    let on_disconnect = Arc::clone(events);
    socket.on_disconnect(async move || {
        let clients = on_disconnect.clients.fetch_sub(1, Ordering::Relaxed) - 1;
        log::info("[TWITCHEVENTS] Socket disconnected", json!({ "clients": clients }));
    });

    socket.on("getVersion", async |ack: AckSender| {
        // Fails only if the client is gone.
        let _ = ack.send(&env::var("COMMIT_HASH").ok());
    });

    let conduit = Arc::clone(events);
    socket.on(
        "getConduitData",
        async move |socket: SocketRef, TryData(options): TryData<Value>| {
            let refresh = options.is_ok_and(|options| options["forceRefresh"] == true);
            log::info("[TWITCHEVENTS] Getting conduit data", json!({ "forceRefresh": refresh }));
            let _ = match conduit.twitch.conduit_id(refresh).await {
                Some(id) => socket.emit("conduitData", &json!({ "conduitId": id })),
                None => {
                    log::error("[TWITCHEVENTS] Failed to fetch conduit ID", json!({}));
                    socket.emit("conduitError", &json!({ "error": "Failed to fetch conduit ID" }))
                }
            };
        },
    );

    let grant = Arc::clone(events);
    socket.on("grant", async move |TryData(id): TryData<String>| {
        let id = id.unwrap_or_default();
        log::info("[TWITCHEVENTS] Granting events for user", json!({ "providerAccountId": id }));
        if id == grant.twitch.bot_id() {
            log::info("Bot was granted in twitch-events!", json!({}));
            grant.twitch.set_bot_banned(false);
        }
    });

    let revoke = Arc::clone(events);
    socket.on("revoke", async move |TryData(id): TryData<String>| {
        if let Ok(id) = id {
            revoke.revoke(&id);
        }
    });

    for (event, start) in [
        ("enable", "[TWITCHEVENTS] Enabling events for user"),
        ("resubscribe", "[TWITCHEVENTS] Resubscribing to events for user"),
    ] {
        let events = Arc::clone(events);
        socket.on(event, async move |TryData(id): TryData<String>| {
            let id = id.unwrap_or_default();
            log::info(start, json!({ "providerAccountId": id }));
            if let Err(error) = events.set_up_user(&id, true).await {
                log::error(
                    &format!("[TWITCHEVENTS] socket {event} handleNewUser failed"),
                    json!({ "error": error.to_string(), "providerAccountId": id }),
                );
            }
        });
    }
}
