//! The items a hero wears, and announcements of new features. Port of `cosmetics.ts`,
//! `capture-cosmetics.ts`, `announce-cosmetics.ts` and `announce-features.ts`.

use crate::app::App;
use crate::channel::View;
use crate::error::Error;
use crate::streamer::Streamer;

/// Whether a new feature is on. Streamers can choose for each one, or for all of them at once.
pub fn is_enabled(_streamer: &Streamer, _setting: &str) -> bool {
    todo!()
}

impl App {
    /// Stores what the hero in the latest packet wears, for the streamer's page. Returns how many
    /// items that are.
    pub async fn capture_cosmetics(&self, _view: &View) -> Result<usize, Error> {
        todo!()
    }
}
