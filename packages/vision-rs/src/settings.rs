/// The environment variables that change what recognition reads. `APPLY_BLUR`, `ADD_BORDER`
/// and `EXTRACT_RANK_BANNERS` are missing because the service always turns them on.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// `HERO_CONFIDENCE_THRESHOLD`
    pub hero_confidence_threshold: f64,
    /// `IN_GAME_CONFIDENCE_THRESHOLD`
    pub in_game_confidence_threshold: f64,
    /// `MIN_VALID_SLOTS`
    pub min_valid_slots: i64,
    /// `MIN_PICK_SCREEN_SLOTS`
    pub min_pick_screen_slots: i64,
    /// `RESCAN_FRAME_COUNT`, for the caller that samples the clip.
    pub rescan_frame_count: i64,
    /// `SAMPLE_FRAME_COUNT`, for the caller that samples the clip.
    pub sample_frame_count: i64,
    /// `COLOR_CORRECTION`: send frames and portraits through Lab and back, as `load_image` does.
    pub color_correction: bool,
    /// `TOPBAR_RANK_MIN_CONF`
    pub rank_min_confidence: f64,
    /// `TOPBAR_RANK_FONT_SIZE`
    pub rank_font_size: i64,
    pub cards: DraftCards,
    pub top_bar: TopBar,
}

/// Where the name cards of a Team Draft screen are, on a screen of the base size.
#[derive(Debug, Clone, PartialEq)]
pub struct DraftCards {
    /// `DRAFT_BASE_WIDTH`, also the base of [`TopBar`].
    pub base_width: i64,
    /// `DRAFT_BASE_HEIGHT`, also the base of [`TopBar`].
    pub base_height: i64,
    /// `DRAFT_Y_START`
    pub y_start: i64,
    /// `DRAFT_Y_END`
    pub y_end: i64,
    /// `DRAFT_X_START_1`
    pub x_start: i64,
    /// `DRAFT_GAP`
    pub gap: i64,
    /// `DRAFT_NUM_NAMES`
    pub names: i64,
    /// `DRAFT_NAME_WIDTH`
    pub name_width: i64,
}

/// Where the names and ranks of the All Pick top bar are.
#[derive(Debug, Clone, PartialEq)]
pub struct TopBar {
    /// `TOPBAR_Y_START`
    pub y_start: i64,
    /// `TOPBAR_Y_END`
    pub y_end: i64,
    /// `TOPBAR_X_LEFT`
    pub x_left: i64,
    /// `TOPBAR_X_RIGHT`
    pub x_right: i64,
    /// `TOPBAR_PITCH`
    pub pitch: i64,
    /// `TOPBAR_NAME_WIDTH`
    pub name_width: i64,
    /// `TOPBAR_RANK_Y_START`
    pub rank_y_start: i64,
    /// `TOPBAR_RANK_Y_END`
    pub rank_y_end: i64,
    /// `TOPBAR_RANK_X_INSET_LEFT`
    pub rank_inset_left: i64,
    /// `TOPBAR_RANK_X_INSET_RIGHT`
    pub rank_inset_right: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hero_confidence_threshold: 0.75,
            in_game_confidence_threshold: 0.30,
            min_valid_slots: 8,
            min_pick_screen_slots: 8,
            rescan_frame_count: 3,
            sample_frame_count: 8,
            color_correction: false,
            rank_min_confidence: 10.0,
            rank_font_size: 13,
            cards: DraftCards {
                base_width: 1920,
                base_height: 1080,
                y_start: 480,
                y_end: 515,
                x_start: 125,
                gap: 10,
                names: 8,
                name_width: 200,
            },
            top_bar: TopBar {
                y_start: 82,
                y_end: 108,
                x_left: 196,
                x_right: 1090,
                pitch: 125,
                name_width: 124,
                rank_y_start: 50,
                rank_y_end: 72,
                rank_inset_left: 20,
                rank_inset_right: 24,
            },
        }
    }
}

impl Settings {
    /// Reads the process environment. The error names a variable that is not a number.
    pub fn from_env() -> Result<Self, String> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// Like [`Settings::from_env`], with another source of the variables.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        fn number<T: std::str::FromStr>(
            var: &impl Fn(&str) -> Option<String>,
            name: &str,
            target: &mut T,
        ) -> Result<(), String> {
            if let Some(value) = var(name) {
                *target = value.trim().parse().map_err(|_| format!("{name} is not a number"))?;
            }
            Ok(())
        }

        let mut settings = Self::default();
        let s = &mut settings;
        number(&var, "HERO_CONFIDENCE_THRESHOLD", &mut s.hero_confidence_threshold)?;
        number(&var, "IN_GAME_CONFIDENCE_THRESHOLD", &mut s.in_game_confidence_threshold)?;
        number(&var, "MIN_VALID_SLOTS", &mut s.min_valid_slots)?;
        number(&var, "MIN_PICK_SCREEN_SLOTS", &mut s.min_pick_screen_slots)?;
        number(&var, "RESCAN_FRAME_COUNT", &mut s.rescan_frame_count)?;
        number(&var, "SAMPLE_FRAME_COUNT", &mut s.sample_frame_count)?;
        number(&var, "TOPBAR_RANK_MIN_CONF", &mut s.rank_min_confidence)?;
        number(&var, "TOPBAR_RANK_FONT_SIZE", &mut s.rank_font_size)?;
        number(&var, "DRAFT_BASE_WIDTH", &mut s.cards.base_width)?;
        number(&var, "DRAFT_BASE_HEIGHT", &mut s.cards.base_height)?;
        number(&var, "DRAFT_Y_START", &mut s.cards.y_start)?;
        number(&var, "DRAFT_Y_END", &mut s.cards.y_end)?;
        number(&var, "DRAFT_X_START_1", &mut s.cards.x_start)?;
        number(&var, "DRAFT_GAP", &mut s.cards.gap)?;
        number(&var, "DRAFT_NUM_NAMES", &mut s.cards.names)?;
        number(&var, "DRAFT_NAME_WIDTH", &mut s.cards.name_width)?;
        number(&var, "TOPBAR_Y_START", &mut s.top_bar.y_start)?;
        number(&var, "TOPBAR_Y_END", &mut s.top_bar.y_end)?;
        number(&var, "TOPBAR_X_LEFT", &mut s.top_bar.x_left)?;
        number(&var, "TOPBAR_X_RIGHT", &mut s.top_bar.x_right)?;
        number(&var, "TOPBAR_PITCH", &mut s.top_bar.pitch)?;
        number(&var, "TOPBAR_NAME_WIDTH", &mut s.top_bar.name_width)?;
        number(&var, "TOPBAR_RANK_Y_START", &mut s.top_bar.rank_y_start)?;
        number(&var, "TOPBAR_RANK_Y_END", &mut s.top_bar.rank_y_end)?;
        number(&var, "TOPBAR_RANK_X_INSET_LEFT", &mut s.top_bar.rank_inset_left)?;
        number(&var, "TOPBAR_RANK_X_INSET_RIGHT", &mut s.top_bar.rank_inset_right)?;
        s.color_correction = var("COLOR_CORRECTION")
            .is_some_and(|v| ["1", "true", "yes"].contains(&v.to_lowercase().as_str()));
        Ok(settings)
    }
}
