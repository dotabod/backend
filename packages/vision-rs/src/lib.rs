//! The Vision service. The recognition is what `dota_hero_detection.py`, `glyph_matcher.py`
//! and the screen check of `stream_utils.py` do with one decoded frame. It opens no sockets,
//! files or databases, apart from the Tesseract models and the bundled font. [`service`] is
//! the rest.

#[cfg(test)]
mod cases;
mod glyphs;
mod image;
mod in_game;
mod matching;
mod names;
mod ocr;
mod ops;
mod recognizer;
mod results;
mod screens;
pub mod service;
mod settings;
mod strategy;
mod templates;
mod text;

pub use image::Image;
pub use recognizer::Recognizer;
pub use results::{
    is_low_confidence, is_valid_hud, players, BestFrame, Captains, ColorBars, DetectedColors,
    Draft, DraftLanes, Hero, Layout, Player, Team,
};
pub use settings::{DraftCards, Settings, TopBar};
pub use templates::{HeroInfo, HeroKey, Templates};
