//! The recognition of the Vision service: what `dota_hero_detection.py`, `glyph_matcher.py`
//! and the screen check of `stream_utils.py` do with one decoded frame. It opens no sockets,
//! files or databases, apart from the Tesseract models and the bundled font.

mod image;
mod recognizer;
mod results;
mod settings;
mod templates;

pub use image::Image;
pub use recognizer::Recognizer;
pub use results::{
    is_low_confidence, is_valid_hud, players, BestFrame, Captains, ColorBars, DetectedColors,
    Draft, DraftLanes, Hero, Layout, Player, Team,
};
pub use settings::{DraftCards, Settings, TopBar};
pub use templates::{HeroInfo, HeroKey, Templates};
