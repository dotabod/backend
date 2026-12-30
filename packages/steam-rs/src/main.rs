use std::env;
use std::process::ExitCode;
use std::time::Duration;

use dotabod_common::{heartbeat, log};
use dotabod_steam::{build, Account, Config, Environment, Link, Stop};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::signal::unix::{signal, SignalKind};
use tokio::time::timeout;

const PORT: u16 = 5035;
/// Below the 90 seconds, the Game Coordinator is only being restarted.
const GC_PATIENCE: Duration = Duration::from_secs(90);
const LOG_OFF_WITHIN: Duration = Duration::from_secs(2);

fn variable(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let (server, session, steam) = build(Config {
        account: Account {
            name: variable("STEAM_USER"),
            password: variable("STEAM_PASS"),
            refresh_token: variable("STEAM_REFRESH_TOKEN").map(|token| token.trim().to_owned()),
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

    heartbeat::start("uptime heartbeat", variable("KUMA_PUSH_URL"), Duration::ZERO, || async {
        heartbeat::Status { up: true, message: "OK".to_owned() }
    });
    let link = steam.clone();
    heartbeat::start("steam gc heartbeat", variable("KUMA_PUSH_URL_GC"), GC_PATIENCE, move || {
        let up = link.link() == Link::Ready;
        let message = if up { "connected" } else { "steam gc disconnected" };
        async move { heartbeat::Status { up, message: message.to_owned() } }
    });

    let listener = match TcpListener::bind(("0.0.0.0", PORT)).await {
        Ok(listener) => listener,
        Err(error) => {
            log::error("Could not listen", json!({ "error": error.to_string(), "port": PORT }));
            return ExitCode::FAILURE;
        }
    };
    tokio::spawn(async move { axum::serve(listener, server).await });

    let mut session = tokio::spawn(session.run());
    tokio::select! {
        stop = &mut session => match stop {
            Ok(Stop::LoggedOff) => ExitCode::SUCCESS,
            Ok(Stop::GaveUp) | Err(_) => ExitCode::FAILURE,
        },
        () = told_to_stop() => {
            steam.log_off();
            let _ = timeout(LOG_OFF_WITHIN, session).await;
            log::info("[STEAM] Manually closed steam", json!({}));
            ExitCode::SUCCESS
        }
    }
}

async fn told_to_stop() {
    let (Ok(mut terminate), Ok(mut interrupt)) =
        (signal(SignalKind::terminate()), signal(SignalKind::interrupt()))
    else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
}
