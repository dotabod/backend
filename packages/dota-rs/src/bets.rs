//! Opens a Twitch prediction for each match and closes it with the result. Port of the betting
//! half of `gsi-handler.ts`.

use std::sync::Arc;

use serde_json::Value;

use crate::app::App;
use crate::channel::Channel;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Team {
    Radiant,
    Dire,
}

impl Team {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "radiant" => Some(Self::Radiant),
            "dire" => Some(Self::Dire),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Radiant => "radiant",
            Self::Dire => "dire",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Radiant => Self::Dire,
            Self::Dire => Self::Radiant,
        }
    }
}

impl App {
    /// Stores the result of the tracked match, changes MMR and closes the prediction. Without a
    /// winner it is taken from the latest packet or asked from Steam. `valve` is Steam's answer to
    /// `getMatchMinimalDetails`, if there is one.
    pub async fn close_bets(
        self: &Arc<Self>,
        _channel: &Arc<Channel>,
        _winner: Option<Team>,
        _valve: Option<&Value>,
    ) {
        todo!()
    }

    /// Forgets the current match, in memory and in Redis. Does nothing while Redis is away, so
    /// that a match it still tracks is not closed twice.
    pub async fn reset_match(&self, _channel: &Channel) {
        todo!()
    }

    /// Deletes what Redis holds about the current match. Returns whether that worked.
    pub(crate) async fn delete_match_data(&self, _channel: &Channel) -> bool {
        todo!()
    }
}
