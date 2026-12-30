//! What is remembered about a streamer's match between packets. Lost on a restart, unlike the
//! part in Redis.

use std::collections::HashSet;

use tokio::time::Instant;

use crate::queue::{Queue, TaskId};
use crate::ranks::MedalRequest;
use crate::reminders::{Idle, NeutralItems, Treads};
use crate::snapshot::Snapshot;

/// A Steam account that belongs to another user, and when that was last checked.
#[derive(Clone, Copy, Debug)]
pub struct MultiAccount {
    pub steam_id: u32,
    pub checked_at: Instant,
}

/// Work that is pointless once the match is over.
#[derive(Default)]
pub struct Tasks {
    pub open_bet: Option<TaskId>,
    pub bounties: Option<TaskId>,
    pub kill_streak: Option<TaskId>,
}

/// In-game chat on its way to the translator.
#[derive(Default)]
pub struct Talk {
    /// Lines of the next batch.
    pub waiting: Vec<(i64, String)>,
    /// Earlier texts, which explain short replies, and when they were translated.
    pub earlier: Vec<(String, Instant)>,
}

#[derive(Default)]
pub struct Game {
    pub multi_account: Option<MultiAccount>,
    /// A Steam account is being looked up or stored.
    pub linking: bool,
    /// Accounts that chat was warned about, and when.
    pub sharing_told: Vec<(u32, Instant)>,
    /// The last medal sent to the overlay.
    pub medal: Option<MedalRequest>,
    /// What the overlay hides. The outer `None` means that it was not told yet, the inner one that
    /// it hides nothing.
    pub block: Option<Option<&'static str>>,
    pub seen_events: HashSet<String>,
    pub snapshot: Snapshot,

    /// From the first check for a bet until it is open.
    pub opening: bool,
    pub ending: bool,
    /// Redis failed while the match was being closed. The next packet tries again.
    pub retry_ending: bool,
    /// Steam is being asked how a match ended that the streamer left.
    pub checking_exit: bool,
    /// Redis forgets a closed match only later. If that fails, a later packet must not close the
    /// match and change MMR again.
    pub closed_match: Option<String>,
    pub tasks: Tasks,

    /// The streamer's slot, as stored in Redis. The outer `None` means that it was not read yet.
    pub hero_slot: Option<Option<i64>>,
    /// The match whose kind is known or cannot be found out.
    pub lobby_checked: Option<String>,
    pub lobby_retry_at: Option<Instant>,

    /// As stored in Redis, or `None` if not read yet.
    pub midas: Option<Idle>,
    pub scroll: Option<Idle>,
    pub treads: Treads,
    pub treads_unsaved: bool,
    pub neutral_items: NeutralItems,
    pub bounty_heroes: Vec<&'static str>,
    pub talk: Talk,
    /// The announcement of the cosmetics page was sent, now or earlier.
    pub feature_told: bool,
}

impl Game {
    /// Forgets what Redis holds, so that it is read again.
    pub fn forget_stored(&mut self) {
        self.hero_slot = None;
        self.midas = None;
        self.scroll = None;
    }

    /// Starts over for the next match.
    pub fn reset(&mut self, queue: &Queue) {
        self.forget_stored();
        self.multi_account = None;
        self.block = None;
        self.seen_events = HashSet::new();
        self.snapshot = Snapshot::default();
        self.opening = false;
        self.ending = false;
        self.retry_ending = false;
        self.checking_exit = false;
        self.treads = Treads::default();
        self.treads_unsaved = false;
        self.neutral_items.reset();
        self.bounty_heroes = Vec::new();
        // A bet that opens after its match blocks the bet of the next one.
        let Tasks { open_bet, bounties, kill_streak } = std::mem::take(&mut self.tasks);
        for task in [open_bet, bounties, kill_streak].into_iter().flatten() {
            queue.cancel(task);
        }
    }
}
