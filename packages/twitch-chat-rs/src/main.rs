use std::net::Ipv6Addr;
use std::sync::Arc;
use std::time::Duration;
use std::{env, io, process};

use axum::serve::ListenerExt;
use dotabod_common::database::Database;
use dotabod_common::heartbeat::Status;
use dotabod_common::twitch::{Config, Twitch};
use dotabod_common::{health, heartbeat, log, report, signal};
use dotabod_twitch_chat::{Chat, Service, Settings};
use serde_json::json;
use tokio::net::TcpListener;

const PORT: u16 = 5005;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    report::start();
    let result = tokio::select! {
        result = run() => result,
        stopped = signal::stopped() => stopped.map_err(|error| error.to_string()),
    };
    if let Err(error) = result {
        log::error("Error during startup", json!({ "error": error }));
        report::exit_after_reporting(1);
    }
    // Returning would wait for name lookups that are still running.
    process::exit(0);
}

/// Returns only if it cannot start.
async fn run() -> Result<(), String> {
    let read = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
    let required = |name: &str| read(name).ok_or_else(|| format!("{name} not set"));
    for name in ["TWITCH_BOT_PROVIDERID", "TWITCH_CLIENT_ID", "TWITCH_CLIENT_SECRET"] {
        required(name)?;
    }
    let database = Database::new(&required("DB_URL")?, &required("DB_SECRET")?);
    let database = Arc::new(database.map_err(|error| error.to_string())?);
    let twitch = Twitch::new(Config::from_env(), Arc::clone(&database));
    let settings = Settings {
        events_url: &format!("ws://{}:5015", required("HOST_TWITCH_EVENTS")?),
        eventsub_url: read("EVENTSUB_URL")
            .unwrap_or_else(|| "wss://eventsub.wss.twitch.tv/ws".to_owned()),
        speed: 1,
    };
    let twitch = twitch.map_err(|error| error.to_string())?;
    let service = Service::new(Arc::clone(&database), twitch, settings);

    let listener = listen(PORT).await.map_err(|error| format!("port {PORT}: {error}"))?;
    // Waiting to fill a packet would only delay chat messages.
    let listener = listener.tap_io(|connection| {
        let _ = connection.set_nodelay(true);
    });
    let server = tokio::spawn(async move { axum::serve(listener, service.sockets).await });

    if service.chat.twitch().bot_is_banned().await {
        log::error("Bot is banned!", json!({}));
    }
    start_heartbeats(service.chat, database);
    tokio::spawn(service.link.run());
    match server.await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

fn start_heartbeats(chat: Arc<Chat>, database: Arc<Database>) {
    let url = |name: &str| env::var(name).ok();
    let patience = Duration::from_secs(90);
    heartbeat::start("uptime heartbeat", url("KUMA_PUSH_URL"), Duration::ZERO, || async {
        Status { up: true, message: "OK".to_owned() }
    });
    heartbeat::start("eventsub heartbeat", url("KUMA_PUSH_URL_EVENTSUB"), patience, move || {
        let up = chat.is_eventsub_connected();
        let message = if up { "connected" } else { "eventsub disconnected" };
        async move { Status { up, message: message.to_owned() } }
    });
    let name = "twitch-chat supabase heartbeat";
    heartbeat::start(name, url("KUMA_PUSH_URL_SUPABASE"), patience, move || {
        let database = Arc::clone(&database);
        async move { health::database(&database).await }
    });
}

/// Listens on IPv4 and IPv6, or only on IPv4 where the other is turned off.
async fn listen(port: u16) -> io::Result<TcpListener> {
    match TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).await {
        Ok(listener) => Ok(listener),
        Err(_) => TcpListener::bind(("0.0.0.0", port)).await,
    }
}
