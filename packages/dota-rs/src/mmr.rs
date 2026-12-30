//! Stores a new MMR and tells chat about it. Port of `update-mmr.ts`.

use std::sync::Arc;

use crate::app::App;
use crate::error::Error;

pub struct MmrChange<'a> {
    pub token: &'a str,
    /// Without one the MMR is kept on the user until an account is linked.
    pub steam_id: Option<u32>,
    pub current: f64,
    /// Anything outside of 0 to 20000 becomes 0, which means uncalibrated.
    pub new: f64,
    /// Also sets the MMR of an uncalibrated account.
    pub force: bool,
    pub tell_chat: bool,
}

impl App {
    pub async fn update_mmr(self: &Arc<Self>, _change: MmrChange<'_>) -> Result<(), Error> {
        todo!()
    }
}
