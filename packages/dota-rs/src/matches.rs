//! Results given by moderators or by Valve after a match. Port of `resolve-match.ts`.

use std::sync::Arc;

use dotabod_common::database;
use serde_json::Value;

use crate::app::App;
use crate::channel::Channel;
use crate::streamer::Streamer;

/// A match of this stream that has a result.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub match_id: String,
    pub hero_name: Option<String>,
    pub won: bool,
}

impl App {
    /// Sets or corrects the result of an earlier match of this stream. Returns the answer for the
    /// moderator `by`.
    pub async fn resolve_match(
        self: &Arc<Self>,
        _channel: &Arc<Channel>,
        _match_id: &str,
        _won: bool,
        _by: &str,
    ) -> Result<String, database::Error> {
        todo!()
    }

    /// The newest first. Leaves out `except`.
    pub async fn resolved_matches(
        &self,
        _streamer: &Streamer,
        _limit: u32,
        _except: Option<&str>,
    ) -> Vec<Resolved> {
        todo!()
    }

    /// Steam's short summary of a match, or `None` if it has none.
    pub async fn match_details(&self, _match_id: &str) -> Option<Value> {
        todo!()
    }

    /// Closes one prediction, which may not be the latest. Returns whether that worked.
    pub async fn close_prediction_by_id(
        &self,
        _streamer: &Streamer,
        _prediction_id: &str,
        _match_id: &str,
        _won: bool,
    ) -> bool {
        todo!()
    }
}
