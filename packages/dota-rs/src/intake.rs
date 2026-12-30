//! Receives packets and acts on them. Port of `validate-token.ts`, `event-handler.ts` and
//! `newdata.ts`.

use std::sync::Arc;

use crate::accounts::Who;
use crate::app::App;
use crate::channel::Channel;
use crate::http::Reply;
use crate::packet::Object;

impl App {
    /// Takes a packet from Dota and returns what to answer.
    pub async fn receive(self: &Arc<Self>, _packet: Object) -> Reply {
        todo!()
    }

    /// Sends the current state to an overlay that just connected.
    pub async fn overlay_connected(self: &Arc<Self>, _token: &str) {
        todo!()
    }

    /// Hides the overlays of streamers whose Dota stopped sending, and frees old packets. Call
    /// every 15 seconds.
    pub fn expire_packets(&self) {
        todo!()
    }

    /// Called when the Steam service has stored a complete roster.
    pub async fn roster_stored(self: &Arc<Self>, _token: &str, _match_id: &str) {
        todo!()
    }

    /// Reads the stored account again, for example after a sign-in.
    pub async fn reload(self: &Arc<Self>, who: Who<'_>) -> Option<Arc<Channel>> {
        if let Some(channel) = self.channels.get(who) {
            self.forget(&channel).await;
        }
        self.find(who).await
    }
}
