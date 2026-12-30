//! What is remembered about a streamer's match between packets. Lost on a restart, unlike the
//! part in Redis.

use std::collections::HashSet;
use std::time::Instant;

use crate::ranks::MedalRequest;

/// A Steam account that belongs to another user, and when that was last checked.
#[derive(Clone, Copy, Debug)]
pub struct MultiAccount {
    pub steam_id: u32,
    pub checked_at: Instant,
}

#[derive(Default)]
pub struct Game {
    pub multi_account: Option<MultiAccount>,
    /// The last medal sent to the overlay.
    pub medal: Option<MedalRequest>,
    pub seen_events: HashSet<String>,
}
