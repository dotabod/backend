//! The service around the recognition: `api_server.py` and what it imports.

mod align;
mod app;
mod conditional;
mod db;
mod frames;
mod heroes;
mod http;
mod json;
mod log;
mod params;
mod picture;
mod pipeline;
mod requests;
mod stream;
mod twitch;
mod video;
mod worker;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use std::{env, panic};

use dotabod_common::signal;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

pub use log::Logger;

/// How long gunicorn lets running requests finish.
const GRACE: Duration = Duration::from_secs(30);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(8);

/// Whether the service of this container answers on its port.
pub async fn healthy() -> bool {
    let port = env::var("PORT").unwrap_or_else(|_| "5000".to_owned());
    let url = format!("http://127.0.0.1:{port}/health");
    let request = reqwest::Client::new().get(url).timeout(HEALTH_TIMEOUT);
    request.send().await.is_ok_and(|response| response.status().is_success())
}

/// Serves until the process is told to stop.
pub async fn run() -> Result<(), String> {
    // An exception in Python ends a request or a worker, not the service.
    panic::set_hook(Box::new(|panic| {
        app::LOG.error(format!("Unhandled error: {panic}"));
    }));
    let config = app::Config::from_vars(|name| env::var(name).ok())?;
    let port = config.port;
    let app = app::App::new(config)?;
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .await
        .map_err(|error| format!("Could not listen on port {port}: {error}"))?;
    app::LOG.info(format!("Starting Dota 2 Hero Detection API server on port {port}"));

    let (stop, stopped) = oneshot::channel::<()>();
    let server = axum::serve(
        listener,
        http::router(Arc::clone(&app)).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let limit = async {
        signal::stopped().await.map_err(|error| error.to_string())?;
        let _ = stop.send(());
        tokio::time::sleep(GRACE).await;
        Ok::<_, String>(())
    };
    tokio::select! {
        served = server => served.map_err(|error| error.to_string()),
        limit = limit => limit,
    }
}
