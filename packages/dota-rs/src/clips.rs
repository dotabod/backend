//! Creates clips of the draft and the match for Vision. Port of `clip-schedule.ts` and
//! `create-ready-clip.ts`.

use std::sync::Arc;

use crate::app::App;

impl App {
    /// Schedules the clips again that a restart interrupted. Call once at the start.
    pub async fn restore_clips(self: &Arc<Self>) {
        todo!()
    }
}
