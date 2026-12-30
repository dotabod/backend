use std::borrow::Cow;

use dotabod_common::log;
use serde_json::json;

use crate::glyphs::RankReader;
use crate::ocr::Engines;
use crate::ops::color;
use crate::ops::correlate::Correlator;
use crate::strategy::{self, Bar};
use crate::{
    is_low_confidence, screens, BestFrame, Captains, ColorBars, Draft, Hero, Image, Settings,
    Templates,
};

// The service shares one between its threads.
const _: fn() = || {
    fn shared<T: Send + Sync>() {}
    shared::<Recognizer>();
};

/// Reads frames. A frame is a decoded BGR image as `cv2.imread` returns it, so a frame that
/// Python writes to a JPEG file first must take the same way here. All methods block for
/// CPU work and can be called from several threads.
pub struct Recognizer {
    pub(crate) settings: Settings,
    pub(crate) templates: Templates,
    pub(crate) correlator: Correlator,
    /// `None` if FreeType cannot use the bundled font. Tesseract then reads the ranks.
    pub(crate) ranks: Option<RankReader>,
    pub(crate) engines: Engines,
}

impl Recognizer {
    pub fn new(settings: Settings, templates: Templates) -> Self {
        let ranks = RankReader::new(settings.rank_font_size)
            .inspect_err(|error| {
                let fields = json!({ "error": error.to_string() });
                log::warn("Font-exact rank reader unavailable, using OCR only", fields);
            })
            .ok();
        let engines = Engines::default();
        Self { settings, templates, correlator: Correlator::new(), ranks, engines }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// What `load_image` does to a frame after decoding it.
    fn corrected<'a>(&self, frame: &'a Image) -> Cow<'a, Image> {
        if self.settings.color_correction {
            Cow::Owned(color::lab_round_trip(frame))
        } else {
            Cow::Borrowed(frame)
        }
    }

    /// `detect_hero_color_bars`
    pub fn color_bars(&self, frame: &Image) -> ColorBars {
        strategy::color_bars(&self.corrected(frame))
    }

    /// The first half of `process_frames_for_heroes`: scores the frames from the last to the
    /// first and stops at a perfect one. `frame` loads one frame, or returns `None`.
    pub fn best_frame(
        &self,
        count: usize,
        mut frame: impl FnMut(usize) -> Option<Image>,
    ) -> BestFrame {
        let mut best = BestFrame::default();
        for index in (0..count).rev() {
            let Some(bars) = frame(index).map(|image| self.color_bars(&image)) else {
                continue;
            };
            if bars.match_score > best.match_score {
                best = BestFrame {
                    index: Some(index),
                    match_score: bars.match_score,
                    colors: bars.colors,
                };
                if best.match_score == 1.0 {
                    break;
                }
            }
        }
        best
    }

    /// The strategy panel, `process_frame_for_heroes`: heroes, player names and ranks, Radiant
    /// first and by position. `debug` is the request parameter, which changes how a rank of 0
    /// is reported.
    pub fn heroes(&self, frame: &Image, debug: bool) -> Vec<Hero> {
        self.strategy_heroes(&self.corrected(frame), debug, None)
    }

    /// `redetect_low_confidence_slots`: reads further frames of the clip for the slots below
    /// `hero_confidence_threshold`. Frames are taken one by one, and only while one is weak.
    pub fn rescan(
        &self,
        mut heroes: Vec<Hero>,
        frames: impl IntoIterator<Item = Image>,
        debug: bool,
    ) -> Vec<Hero> {
        let threshold = self.settings.hero_confidence_threshold;
        let mut weak: Vec<_> = heroes
            .iter()
            .filter(|hero| is_low_confidence(hero, threshold))
            .map(|hero| ((hero.team, hero.position), hero.match_score))
            .collect();
        let mut frames = frames.into_iter();
        while !weak.is_empty() {
            let Some(frame) = frames.next() else {
                break;
            };
            for found in self.strategy_heroes(&self.corrected(&frame), debug, Some(&weak)) {
                let slot = (found.team, found.position);
                let Some(index) = weak.iter().position(|&(weak, _)| weak == slot) else {
                    continue;
                };
                let Some(held) = heroes.iter_mut().find(|h| (h.team, h.position) == slot) else {
                    continue;
                };
                if found.match_score > held.match_score {
                    if is_low_confidence(&found, threshold) {
                        weak[index].1 = found.match_score;
                    } else {
                        weak.remove(index);
                    }
                    *held = found;
                }
            }
        }
        heroes
    }

    /// `extract_team_captains_from_frame`. `None` is an empty object in the reply.
    pub fn captains(&self, frame: &Image) -> Option<Captains> {
        let frame = self.corrected(frame);
        Bar::of(&frame).map(|bar| self.read_captains(bar, &frame))
    }

    /// The draft screen: `None` when `isFrameDraft` says no, else the result of `processDraft`.
    /// `debug` changes nothing but the pictures that Python saves.
    pub fn draft(&self, frame: &Image, _debug: bool) -> Option<Draft> {
        self.read_draft(&self.corrected(frame))
    }

    /// The All Pick screen before the heroes are picked, `_read_pick_screen_roster`: names and
    /// ranks with `hero_id` 0.
    pub fn pick_screen(&self, frame: &Image) -> Option<Vec<Hero>> {
        self.read_pick_screen(&self.corrected(frame))
    }

    /// The in-game top bar, `process_frame_for_in_game_heroes`: heroes only. The caller marks
    /// and checks them with `in_game_confidence_threshold`.
    pub fn in_game(&self, frame: &Image) -> Vec<Hero> {
        self.in_game_heroes(&self.corrected(frame))
    }

    /// `is_preparing_screen` of `stream_utils.py`: an advert or a loading screen.
    pub fn is_preparing_screen(&self, frame: &Image) -> bool {
        screens::is_preparing(&self.engines, frame)
    }
}
