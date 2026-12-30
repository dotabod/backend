//! Stopping the process.

use std::io;

use tokio::signal::unix::{signal, SignalKind};

/// Resolves when the process is asked to stop. The main process of a container ignores SIGTERM
/// unless it listens for it.
pub async fn stopped() -> io::Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    Ok(())
}
