//! Starts the service. Port of `src/index.ts` and `dota/index.ts`.

use std::env;
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::heartbeat::{self, Status};
use dotabod_common::i18n::I18n;
use dotabod_common::realtime::Realtime;
use dotabod_common::{health, log, report, signal, Object};
use dotabod_dota::app::{App, Inputs};
use dotabod_dota::commands::run::Commands;
use dotabod_dota::config::Config;
use dotabod_dota::locales::Locales;
use dotabod_dota::profanity::Moderator;
use dotabod_dota::server::{serve, IDLE_TIMEOUT, PORT};
use dotabod_dota::service::Service;
use dotabod_dota::watcher::{self, Watcher};
use dotabod_dota::{inputs, jobs, overlay_socket};
use mimalloc::MiMalloc;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::time::Instant;

/// Packets are parsed into many small pieces. With the allocator of the C library that takes
/// nearly twice the CPU time.
#[global_allocator]
static ALLOCATOR: MiMalloc = MiMalloc;

async fn run(started: Instant) -> Result<(), Box<dyn Error>> {
    let environment = env::var("DOTABOD_ENV").unwrap_or_default();
    log::info("Starting on", json!({ "env": environment }));
    let config = Config::from_env();
    let locales = Locales::load(&config.locales)
        .inspect_err(|error| {
            log::error("Translations setup failed", json!({ "error": error.to_string() }));
        })
        .ok();
    let translations =
        locales.as_ref().map_or_else(|| I18n::new(&Object::new()), Locales::translations);
    let (app, Inputs { overlays, steam, chat, events, matches }) =
        App::start(config, translations).await?;
    start_heartbeats(&app);

    let service = Service::new(Arc::clone(&app));
    let name = if environment == "production" { "dota" } else { "dev-dota" };
    let Config { database_url, database_secret, .. } = &app.config;
    let changes = Realtime::new(database_url, database_secret, name, &watcher::LISTEN).listen();
    let watcher = Watcher {
        streamers: Arc::clone(&service),
        database: Arc::clone(&app.database),
        blocked: Arc::clone(&app.blocked),
    };
    tokio::spawn(watcher::run(Arc::new(watcher), changes));

    // Both before the first packet: it could schedule a clip again or look a dead token up.
    app.restore_clips().await;
    let moderator = Moderator::from_env(app.http.clone());
    // Together, because each waits several seconds for a database that is away.
    let ((), commands) =
        tokio::join!(app.blocked.load(&app.database), Commands::start(Arc::clone(&app), moderator));
    inputs::listen(&app, commands, steam, chat, events, matches);
    let listener = TcpListener::bind(("0.0.0.0", PORT)).await?;
    log::info(&format!("[GSI] Dota 2 GSI listening on *:{PORT}"), json!({}));
    jobs::start(&app, &service, locales, started);
    let overlays = overlay_socket::router(Arc::clone(&service), overlays);
    serve(listener, service, overlays, IDLE_TIMEOUT).await;
    Ok(())
}

/// Whether the service itself runs is seen from outside. These tell what it cannot reach.
fn start_heartbeats(app: &Arc<App>) {
    let url = |name: &str| env::var(format!("KUMA_PUSH_URL_{name}")).ok();
    let status = |up: bool, problem: &str| Status {
        up,
        message: if up { "connected" } else { problem }.to_owned(),
    };
    let redis = Arc::clone(app);
    let patience = Duration::from_secs(60);
    heartbeat::start("dota redis heartbeat", url("REDIS"), patience, move || {
        let up = redis.store.is_ready();
        async move { status(up, "redis disconnected") }
    });
    let steam = Arc::clone(app);
    let patience = Duration::from_secs(90);
    heartbeat::start("dota steam-socket heartbeat", url("STEAM"), patience, move || {
        let up = steam.steam.is_connected();
        async move { status(up, "steam socket disconnected") }
    });
    let database = Arc::clone(app);
    heartbeat::start("dota supabase heartbeat", url("SUPABASE"), patience, move || {
        let app = Arc::clone(&database);
        async move { health::database(&app.database).await }
    });
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let started = Instant::now();
    report::start();
    log::info("Starting 'dota' package", json!({}));
    let result = tokio::select! {
        result = run(started) => result,
        stopped = signal::stopped() => match stopped {
            // Nothing to finish: Dota and the overlays connect again by themselves.
            Ok(()) => std::process::exit(0),
            Err(error) => Err(error.into()),
        },
    };
    let error = result.err().map(|error| error.to_string());
    log::error("Unhandled error occurred. Exiting...", json!({ "error": error }));
    report::exit_after_reporting(1);
}
