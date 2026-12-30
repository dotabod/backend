use std::net::Ipv6Addr;
use std::sync::Arc;
use std::time::Duration;
use std::{env, io, process};

use axum::Router;
use dotabod_common::database::Database;
use dotabod_common::realtime::Realtime;
use dotabod_common::twitch::{Config, Twitch};
use dotabod_common::{health, heartbeat, log, report, signal};
use dotabod_twitch_events::{http, sockets, Events, CHANGES};
use serde_json::json;
use tokio::net::TcpListener;

const SOCKET_PORT: u16 = 5015;
const HEALTH_PORT: u16 = 5011;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    report::start();
    if let Err(error) = run().await {
        log::error("Error during startup", json!({ "error": error }));
        report::exit_after_reporting(1);
    }
    // Returning would wait for name lookups that are still running.
    process::exit(0);
}

async fn run() -> Result<(), String> {
    let required = |name: &str| {
        let value = env::var(name).ok().filter(|value| !value.is_empty());
        value.ok_or_else(|| format!("{name} is not set"))
    };
    for name in ["TWITCH_BOT_PROVIDERID", "TWITCH_CLIENT_ID", "TWITCH_CLIENT_SECRET"] {
        required(name)?;
    }
    let (url, secret) = (required("DB_URL")?, required("DB_SECRET")?);
    let database = Database::new(&url, &secret).map_err(|error| error.to_string())?;
    let database = Arc::new(database);
    let twitch = Twitch::new(Config::from_env(), Arc::clone(&database));
    let twitch = twitch.map_err(|error| error.to_string())?;
    let events = Arc::new(Events::new(Arc::clone(&database), twitch, 1));

    if events.twitch().bot_is_banned().await {
        log::error("Bot is banned!", json!({}));
    }
    serve("Socket", SOCKET_PORT, sockets::router(Arc::clone(&events))).await?;
    serve("Health", HEALTH_PORT, http::router(Arc::clone(&events))).await?;

    let monitored = Arc::clone(&database);
    heartbeat::start(
        "twitch-events supabase heartbeat",
        env::var("KUMA_PUSH_URL_SUPABASE").ok(),
        Duration::from_secs(90),
        move || {
            let database = Arc::clone(&monitored);
            async move { health::database(&database).await }
        },
    );

    let is_production = env::var("DOTABOD_ENV").is_ok_and(|name| name == "production");
    let channel = if is_production { "twitch-events" } else { "dev-twitch-events" };
    let mut changes = Realtime::new(&url, &secret, channel, &CHANGES).listen();
    let watcher = Arc::clone(&events);
    tokio::spawn(async move {
        while let Some(change) = changes.recv().await {
            let events = Arc::clone(&watcher);
            tokio::spawn(async move { events.handle_change(change).await });
        }
    });

    let checker = Arc::clone(&events);
    tokio::spawn(async move { checker.keep_checking().await });
    tokio::spawn(async move { events.reconcile().await });
    signal::stopped().await.map_err(|error| error.to_string())
}

async fn serve(name: &str, port: u16, app: Router) -> Result<(), String> {
    let listener = listen(port).await.map_err(|error| format!("port {port}: {error}"))?;
    log::info(&format!("[TWITCHEVENTS] {name} server listening on port {port}"), json!({}));
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(())
}

/// Listens on IPv4 and IPv6, or only on IPv4 where the other is turned off.
async fn listen(port: u16) -> io::Result<TcpListener> {
    match TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).await {
        Ok(listener) => Ok(listener),
        Err(_) => TcpListener::bind(("0.0.0.0", port)).await,
    }
}
