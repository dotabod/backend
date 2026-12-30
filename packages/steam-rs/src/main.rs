use std::net::Ipv6Addr;
use std::time::Duration;
use std::{env, process};

use axum::serve::ListenerExt;
use dotabod_common::{heartbeat, log, report, signal};
use dotabod_steam::{build, Account, Config, Environment, Link, Stop};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::time::timeout;

const PORT: u16 = 5035;
/// For a shorter time the Game Coordinator is only being restarted.
const GC_PATIENCE: Duration = Duration::from_secs(90);
const LOG_OFF_WITHIN: Duration = Duration::from_secs(2);

fn variable(name: &str) -> Option<String> {
    let value = env::var(name).ok()?.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    report::start();
    match run().await {
        Ok(Stop::LoggedOff) => process::exit(0),
        // The session already logged why.
        Ok(Stop::GaveUp) => {}
        Err(error) => log::error("Error during startup", json!({ "error": error })),
    }
    report::exit_after_reporting(1);
}

async fn run() -> Result<Stop, String> {
    let (server, session, steam) = build(Config {
        account: Account {
            name: variable("STEAM_USER"),
            password: variable("STEAM_PASS"),
            refresh_token: variable("STEAM_REFRESH_TOKEN"),
            folder: "./src/steam/volumes".into(),
        },
        environment: match variable("DOTABOD_ENV").as_deref() {
            Some("production") => Environment::Production,
            Some("development") => Environment::Development,
            _ => Environment::Other,
        },
        api: variable("STEAM_API_URL").unwrap_or_else(|| "https://api.steampowered.com".to_owned()),
        api_key: variable("STEAM_WEB_API"),
        mongo: variable("MONGO_URL"),
        version: variable("COMMIT_HASH"),
    });

    // Listens on IPv4 and IPv6, or only on IPv4 where the other is turned off.
    let listener = match TcpListener::bind((Ipv6Addr::UNSPECIFIED, PORT)).await {
        Ok(listener) => listener,
        Err(_) => TcpListener::bind(("0.0.0.0", PORT))
            .await
            .map_err(|error| format!("port {PORT}: {error}"))?,
    };
    // Small answers go out at once, as in Node.
    let listener = listener.tap_io(|stream| {
        let _ = stream.set_nodelay(true);
    });
    tokio::spawn(async move { axum::serve(listener, server).await });

    heartbeat::start("uptime heartbeat", variable("KUMA_PUSH_URL"), Duration::ZERO, || async {
        heartbeat::Status { up: true, message: "OK".to_owned() }
    });
    let link = steam.clone();
    heartbeat::start("steam gc heartbeat", variable("KUMA_PUSH_URL_GC"), GC_PATIENCE, move || {
        let up = link.link() == Link::Ready;
        let message = if up { "connected" } else { "steam gc disconnected" };
        async move { heartbeat::Status { up, message: message.to_owned() } }
    });

    let mut session = tokio::spawn(session.run());
    tokio::select! {
        stop = &mut session => stop.map_err(|error| error.to_string()),
        stopped = signal::stopped() => {
            steam.log_off();
            // Steam would otherwise keep the session for a while, next to the one that follows.
            let _ = timeout(LOG_OFF_WITHIN, session).await;
            log::info("[STEAM] Manually closed steam", json!({}));
            stopped.map(|()| Stop::LoggedOff).map_err(|error| error.to_string())
        }
    }
}
