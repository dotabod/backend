//! Wins and losses of the current stream or a chosen period. Port of `get-wl.ts` and
//! `win-loss-window.ts`.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use serde_json::Value;

use crate::app::App;
use crate::channel::Channel;
use crate::overlay_socket::Window;
use crate::streamer::Streamer;

pub const RANKED: i64 = 7;
pub const SOLO_MMR: f64 = 25.0;
pub const PARTY_MMR: f64 = 20.0;

/// The longest realistic stream.
const DEFAULT_SESSION: SignedDuration = SignedDuration::from_hours(12);

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Replaces the period from the settings.
    pub window: Window,
    /// Whether to mention the MMR won and lost.
    pub with_mmr: bool,
    /// Which kind of match to name first. `None` if it is unknown.
    pub ranked_first: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// The answer to `!wl`. `None` if the matches could not be read.
    pub message: Option<String>,
    /// The list the overlay expects.
    pub lines: Value,
    pub days: Option<u32>,
    /// The length of a challenge, which has a fixed start.
    pub days_total: Option<u32>,
}

/// When the current stream began, or twelve hours ago while it is offline.
pub fn session_start(streamer: &Streamer) -> Timestamp {
    streamer.stream_started.unwrap_or_else(|| Timestamp::now() - DEFAULT_SESSION)
}

impl App {
    pub async fn record(&self, _streamer: &Streamer, _options: &Options) -> Record {
        todo!()
    }

    /// Sends the record to overlays and public profiles. Without `allow_offline`, only while the
    /// stream is live.
    pub fn send_record(self: &Arc<Self>, _channel: &Arc<Channel>, _allow_offline: bool) {
        todo!()
    }
}
