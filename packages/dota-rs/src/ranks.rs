//! Medals, MMR and leaderboard places. Port of `ranks.ts`.

use std::sync::Arc;

use serde_json::Value;

use crate::app::App;
use crate::channel::Channel;
use crate::error::Error;

/// One star of a medal, counted from 0 for Herald 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Star(pub u32);

/// What the medal overlay shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Rank {
    Medal {
        mmr: f64,
        star: Star,
    },
    Immortal {
        mmr: f64,
        /// The place on the leaderboard.
        standing: Option<f64>,
        /// Steam did not answer, so the standing is unknown.
        lookup_failed: bool,
    },
}

/// The rank of a viewer who also uses Dotabod.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    pub tier: u32,
    /// Zero if they are not on the leaderboard.
    pub leaderboard_rank: u32,
}

/// The middle of the MMR range of a medal such as 53, which is Legend 3.
pub fn tier_to_mmr(_tier: u32) -> f64 {
    todo!()
}

pub fn mmr_to_tier(_mmr: f64) -> u32 {
    todo!()
}

/// Such as `Legend☆3`.
pub fn title(_tier: u32) -> String {
    todo!()
}

impl App {
    /// `None` without MMR. With `fresh`, asks Steam instead of using a recent answer.
    pub async fn rank(
        &self,
        _mmr: f64,
        _steam_id: Option<u32>,
        _fresh: bool,
    ) -> Result<Option<Rank>, Error> {
        todo!()
    }

    /// The answer to `!mmr`. `None` without MMR.
    pub async fn describe_rank(
        &self,
        _locale: &str,
        _mmr: f64,
        _steam_id: Option<u32>,
        _show_mmr: bool,
    ) -> Result<Option<String>, Error> {
        todo!()
    }

    /// The rank of the Dotabod user with this Twitch name. Remembered for up to 30 minutes.
    pub async fn rank_profile(&self, _name: &str) -> Option<Profile> {
        todo!()
    }

    /// Sends the streamer's medal to their overlays.
    pub fn send_medal(self: &Arc<Self>, _channel: &Arc<Channel>) {
        todo!()
    }
}

impl Rank {
    /// The JSON the overlay expects.
    pub fn to_json(&self) -> Value {
        todo!()
    }
}
