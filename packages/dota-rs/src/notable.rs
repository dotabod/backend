//! Known players in a match. Port of `notableplayers.ts`.

use std::sync::Arc;

use serde_json::Value;

use crate::app::App;
use crate::channel::{Channel, View};
use crate::roster::Roster;

#[derive(Clone, Debug)]
pub struct Notable {
    /// The answer to `!np`.
    pub description: String,
    /// The list the overlay expects.
    pub players: Vec<Value>,
}

impl App {
    /// `use_own_hero` names the streamer's hero from their packet, which is newer than the
    /// roster. `Err` holds the answer for the viewer.
    pub async fn notable_players(
        &self,
        _view: &View,
        _roster: &Roster,
        _use_own_hero: bool,
    ) -> Result<Notable, String> {
        todo!()
    }

    /// Shows the known players on the overlay for two minutes.
    pub async fn send_notable_players(self: &Arc<Self>, _channel: &Arc<Channel>) {
        todo!()
    }
}
