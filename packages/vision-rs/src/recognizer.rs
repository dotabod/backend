use crate::{BestFrame, Captains, ColorBars, Draft, Hero, Image, Settings, Templates};

/// Reads frames. A frame is a decoded BGR image as `cv2.imread` returns it, so a frame that
/// Python writes to a JPEG file first must take the same way here. All methods block for
/// CPU work and can be called from several threads.
pub struct Recognizer {
    settings: Settings,
    templates: Templates,
}

impl Recognizer {
    pub fn new(settings: Settings, templates: Templates) -> Self {
        Self { settings, templates }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// `detect_hero_color_bars`
    pub fn color_bars(&self, frame: &Image) -> ColorBars {
        todo!("{frame:?} {}", self.templates.is_empty())
    }

    /// The first half of `process_frames_for_heroes`: scores the frames from the last to the
    /// first and stops at a perfect one. `frame` loads one frame, or returns `None`.
    pub fn best_frame(
        &self,
        count: usize,
        mut frame: impl FnMut(usize) -> Option<Image>,
    ) -> BestFrame {
        todo!("{count} {:?}", frame(0))
    }

    /// The strategy panel, `process_frame_for_heroes`: heroes, player names and ranks, Radiant
    /// first and by position. `debug` is the request parameter, which changes how a rank of 0
    /// is reported.
    pub fn heroes(&self, frame: &Image, debug: bool) -> Vec<Hero> {
        todo!("{frame:?} {debug}")
    }

    /// `redetect_low_confidence_slots`: reads further frames of the clip for the slots below
    /// `hero_confidence_threshold`. Frames are taken one by one, and only while one is weak.
    pub fn rescan(
        &self,
        heroes: Vec<Hero>,
        frames: impl IntoIterator<Item = Image>,
        debug: bool,
    ) -> Vec<Hero> {
        todo!("{heroes:?} {} {debug}", frames.into_iter().count())
    }

    /// `extract_team_captains_from_frame`. `None` is an empty object in the reply.
    pub fn captains(&self, frame: &Image) -> Option<Captains> {
        todo!("{frame:?}")
    }

    /// The draft screen: `None` when `isFrameDraft` says no, else the result of `processDraft`.
    pub fn draft(&self, frame: &Image, debug: bool) -> Option<Draft> {
        todo!("{frame:?} {debug}")
    }

    /// The All Pick screen before the heroes are picked, `_read_pick_screen_roster`: names and
    /// ranks with `hero_id` 0.
    pub fn pick_screen(&self, frame: &Image) -> Option<Vec<Hero>> {
        todo!("{frame:?}")
    }

    /// The in-game top bar, `process_frame_for_in_game_heroes`: heroes only. The caller marks
    /// and checks them with `in_game_confidence_threshold`.
    pub fn in_game(&self, frame: &Image) -> Vec<Hero> {
        todo!("{frame:?}")
    }

    /// `is_preparing_screen` of `stream_utils.py`: an advert or a loading screen.
    pub fn is_preparing_screen(&self, frame: &Image) -> bool {
        todo!("{frame:?}")
    }
}
