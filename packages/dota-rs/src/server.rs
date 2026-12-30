//! The one port that packets, overlays and the website use.

use std::io;
use std::sync::Arc;

use axum::serve::ListenerExt;
use axum::Router;
use tokio::net::TcpListener;

use crate::http::{self, Site};

pub const PORT: u16 = 5120;

/// Runs until the process ends. `overlays` is the router from `overlay_socket`.
pub async fn serve<S: Site>(
    listener: TcpListener,
    site: Arc<S>,
    overlays: Router,
) -> io::Result<()> {
    // Replies are small, so waiting to fill a packet would only delay them.
    let listener = listener.tap_io(|connection| {
        let _ = connection.set_nodelay(true);
    });
    axum::serve(listener, overlays.merge(http::router(site))).await
}
