//! The one port that packets, overlays and the website use.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use dotabod_common::log;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use serde_json::json;
use tokio::net::TcpListener;
use tokio::time::sleep;

use crate::http::{self, Site};

pub const PORT: u16 = 5120;
/// Closes connections without a request, so that clients that vanished do not pile up.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// Runs until the process ends. `overlays` is the router from `overlay_socket`.
pub async fn serve<S: Site>(
    listener: TcpListener,
    site: Arc<S>,
    overlays: Router,
    idle_timeout: Duration,
) {
    let app = overlays.merge(http::router(site));
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new()).header_read_timeout(idle_timeout);
    loop {
        let connection = match listener.accept().await {
            Ok((connection, _)) => connection,
            Err(error) => {
                // Such as too many open files, which needs time to pass.
                log::error("Accepting a connection failed", json!({ "error": error.to_string() }));
                sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        // Replies are small, so waiting to fill a packet would only delay them.
        let _ = connection.set_nodelay(true);
        let service = TowerToHyperService::new(app.clone());
        let connection = http.serve_connection(TokioIo::new(connection), service).with_upgrades();
        tokio::spawn(async move {
            // Fails when the client leaves early, which needs no action.
            let _ = connection.await;
        });
    }
}
