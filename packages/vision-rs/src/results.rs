//! What recognition returns. Each type serializes to the JSON that Python puts in its reply.

use serde::ser::{SerializeMap, Serializer};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum Team {
    Radiant,
    Dire,
}

/// One slot of the roster, an entry of `heroes` in the reply.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Hero {
    pub team: Team,
    /// 0 to 4, from the left.
    pub position: u8,
    /// 0 on a pick screen, where no hero is known yet.
    pub hero_id: i64,
    pub hero_name: Option<String>,
    pub hero_localized_name: Option<String>,
    /// Empty from the in-game bar, and absent on a pick screen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    pub match_score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_name: Option<String>,
    /// Height and width of the rank crop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank_banner_shape: Option<[usize; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank_text: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub low_confidence: bool,
    /// `"pick_screen"` for the entries of [`crate::Recognizer::pick_screen`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detection_source: Option<&'static str>,
}

impl Hero {
    /// A slot with no hero in it, as a pick screen has.
    pub(crate) fn unknown(team: Team, position: u8) -> Self {
        Self {
            team,
            position,
            hero_id: 0,
            hero_name: None,
            hero_localized_name: None,
            variant: None,
            match_score: 0.0,
            player_name: None,
            rank_banner_shape: None,
            rank: None,
            rank_text: None,
            low_confidence: false,
            detection_source: None,
        }
    }
}

/// An entry of `players` in the reply.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Player {
    /// 1 to 5.
    pub position: u8,
    pub team: Team,
    pub hero: Option<String>,
    pub hero_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_name: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub low_confidence: bool,
}

/// `build_players_from_heroes`
pub fn players(heroes: &[Hero]) -> Vec<Player> {
    heroes
        .iter()
        .map(|hero| Player {
            position: hero.position + 1,
            team: hero.team,
            hero: hero.hero_localized_name.clone(),
            hero_id: hero.hero_id,
            rank: hero.rank,
            player_name: hero.player_name.clone(),
            low_confidence: hero.low_confidence,
        })
        .collect()
}

pub fn is_low_confidence(hero: &Hero, threshold: f64) -> bool {
    hero.match_score < threshold
}

/// Whether the frame shows a live match: enough slots are read with confidence.
pub fn is_valid_hud(heroes: &[Hero], threshold: f64, min_valid: i64) -> bool {
    let strong = heroes.iter().filter(|hero| !is_low_confidence(hero, threshold)).count();
    !heroes.is_empty() && i64::try_from(strong).is_ok_and(|strong| strong >= min_valid)
}

/// The colours above the ten portraits, as `detect_hero_color_bars` finds them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ColorBars {
    /// The share of the ten slots that have their player colour.
    pub match_score: f64,
    /// `None` when the frame is too small for the top bar.
    pub colors: Option<DetectedColors>,
}

/// `detected_colors` of the reply. `None` in [`ColorBars`] is `{}`.
#[derive(Debug, Clone, PartialEq)]
pub struct DetectedColors {
    /// Red, green and blue of the five slots of each team.
    pub radiant: [[u8; 3]; 5],
    pub dire: [[u8; 3]; 5],
    pub similarities: [f64; 10],
    pub average_similarity: f64,
}

impl Serialize for DetectedColors {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct Slots<'a, T>(&'a [T]);
        impl<T: Serialize> Serialize for Slots<'_, T> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_map(self.0.iter().enumerate().map(|(i, v)| (i.to_string(), v)))
            }
        }
        let mut map = serializer.serialize_map(Some(4))?;
        map.serialize_entry("Radiant", &Slots(&self.radiant))?;
        map.serialize_entry("Dire", &Slots(&self.dire))?;
        map.serialize_entry("color_similarities", &Slots(&self.similarities))?;
        map.serialize_entry("average_similarity", &self.average_similarity)?;
        map.end()
    }
}

/// The frame of a clip with the most player colours.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BestFrame {
    /// `None` when no frame has any, which the reply shows as -1.
    pub index: Option<usize>,
    pub match_score: f64,
    pub colors: Option<DetectedColors>,
}

impl BestFrame {
    /// Whether the frame is good enough to read heroes from: at least 7 of 10 slots.
    pub fn usable(&self) -> bool {
        self.match_score >= 0.7
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Captains {
    #[serde(rename = "Radiant")]
    pub radiant: Option<String>,
    #[serde(rename = "Dire")]
    pub dire: Option<String>,
}

/// Which of the two places on a draft screen the names came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    TopBar,
    Cards,
}

/// A draft screen. Serializes to the result of `processDraft`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Draft {
    /// Always true.
    pub is_draft: bool,
    pub captains: Captains,
    /// `None` when the frame is too small for the top bar.
    #[serde(flatten)]
    pub lanes: Option<DraftLanes>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DraftLanes {
    pub draft_lane_names: Vec<Option<String>>,
    pub draft_name_layout: Layout,
    /// Ten entries.
    pub draft_player_order: Vec<Option<String>>,
}
