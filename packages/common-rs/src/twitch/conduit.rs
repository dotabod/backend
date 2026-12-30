//! The EventSub conduit that all subscriptions deliver to. Port of `conduit-manager.ts`.

use super::Twitch;

impl Twitch {
    /// Returns the conduit, and creates one if there is none. It is remembered for a day unless
    /// `refresh` is set. `None` means it failed, which is already logged.
    pub async fn conduit_id(&self, _refresh: bool) -> Option<String> {
        todo!()
    }

    /// Lets the conduit deliver to a WebSocket session. Tries again up to five times, minus the
    /// `retries` already used, waiting longer each time. Failures are already logged.
    pub async fn assign_shard(&self, _session_id: &str, _conduit_id: &str, _retries: u32) -> bool {
        todo!()
    }
}
