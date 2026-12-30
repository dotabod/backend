//! The strategy panel: where its ten slots are, and what is read from each.

use crate::glyphs::RankReader;
use crate::matching::{self, Candidate, Slot};
use crate::ocr::{self, Options};
use crate::ops::color;
use crate::ops::correlate::{Correlator, Method, HEIGHT, WIDTH};
use crate::ops::{filter, resize};
use crate::screens::rank_boxes;
use crate::templates::Templates;
use crate::{text, ColorBars, DetectedColors, Hero, Image, Recognizer, Team};

const HERO_WIDTH: usize = 108;
const PITCH: usize = 123;
const CLOCK_LEFT: usize = 134;
const CLOCK_RIGHT: usize = 148;
/// Height of the whole bar with names.
const BAR_HEIGHT: usize = 118;
/// The colour strip above each portrait.
const STRIP: usize = 6;
/// Height of a portrait under the strip.
const PORTRAIT: usize = 66;
/// How far the bottom of a slanted slot is moved to the side.
const SKEW: usize = 10;

/// The player colours, in red, green, blue.
const PLAYER_COLORS: [[u8; 3]; 10] = [
    [0x17, 0x78, 0xF8],
    [0x14, 0xFF, 0xB6],
    [0xBE, 0x02, 0xC9],
    [0xF6, 0xFE, 0x0C],
    [0xEC, 0x40, 0x00],
    [0xF1, 0x5A, 0xC0],
    [0x9D, 0xC6, 0x09],
    [0x26, 0xF0, 0xFC],
    [0x04, 0xA1, 0x00],
    [0xA6, 0x62, 0x08],
];

/// Where the top bar is in a frame that is large enough for it.
#[derive(Clone, Copy)]
pub struct Bar {
    center: usize,
}

impl Bar {
    /// `extract_hero_bar`
    pub fn of(frame: &Image) -> Option<Bar> {
        let width = 10 * PITCH + CLOCK_LEFT + CLOCK_RIGHT;
        (frame.width() >= width && frame.height() >= BAR_HEIGHT)
            .then(|| Bar { center: frame.width() / 2 })
    }

    /// The left edge of a slot.
    fn left(self, (team, position): Slot) -> usize {
        let position = usize::from(position);
        match team {
            Team::Radiant => self.center - CLOCK_LEFT - (5 - position) * PITCH,
            Team::Dire => self.center + CLOCK_RIGHT + position * PITCH,
        }
    }

    /// The part of a slot's portrait that is compared, `crop_hero_portrait` of the slanted
    /// slot. All of it is inside the slant, so the mask that Python draws does not matter.
    fn icon_face(self, frame: &Image, slot: Slot) -> Image {
        let left = match slot.0 {
            Team::Radiant => self.left(slot),
            Team::Dire => self.left(slot) - SKEW,
        };
        let (x, y, width, height) = face_box(HERO_WIDTH + SKEW, PORTRAIT);
        frame.crop(left + x, STRIP + y, width, height)
    }

    /// The black and white picture of a player name.
    pub fn name_image(self, frame: &Image, slot: Slot) -> Image {
        let x = match slot.0 {
            Team::Radiant => self.left(slot) + 14,
            Team::Dire => self.left(slot) - 14,
        };
        let area = frame.crop(x, STRIP + PORTRAIT + 5, HERO_WIDTH, 26);
        color::threshold(&color::adjust_levels(&color::gray(&area)), 150, true)
    }

    /// `crop_rank_banner`
    fn rank_banner(self, frame: &Image, slot: Slot) -> Image {
        let x = match slot.0 {
            Team::Radiant => self.left(slot) + 25,
            Team::Dire => self.left(slot) + 15,
        };
        frame.crop(x, 51, HERO_WIDTH - 35, 15)
    }
}

/// Where `crop_hero_portrait` cuts an image of this size: left, top, width and height.
fn face_box(width: usize, height: usize) -> (usize, usize, usize, usize) {
    let scale_x = width as f64 / HERO_WIDTH as f64;
    let scale_y = height as f64 / PORTRAIT as f64;
    let x = (26.0 * scale_x) as usize;
    let crop_width = ((46.0 * scale_x) as usize).min(width.saturating_sub(x));
    let crop_height = ((40.0 * scale_y) as usize).min(height);
    if crop_width == 0 || crop_height == 0 {
        (0, 0, width, height)
    } else {
        (x, 0, crop_width, crop_height)
    }
}

/// `crop_hero_portrait`
pub fn face(portrait: &Image) -> Image {
    let (x, y, width, height) = face_box(portrait.width(), portrait.height());
    portrait.crop(x, y, width, height)
}

/// `detect_hero_color_bars`
pub fn color_bars(frame: &Image) -> ColorBars {
    let Some(bar) = Bar::of(frame) else {
        return ColorBars::default();
    };
    let mut matches = 0;
    let mut teams = [[[0u8; 3]; 5]; 2];
    let similarities: [f64; 10] = std::array::from_fn(|index| {
        let slot = matching::slot(index);
        // The middle of the strip.
        let middle = frame.crop(bar.left(slot) + HERO_WIDTH / 2 - 10, 0, 20, STRIP);
        let mut sums = [0u64; 3];
        for pixel in middle.data().as_chunks::<3>().0 {
            for c in 0..3 {
                sums[c] += u64::from(pixel[c]);
            }
        }
        let count = (middle.width() * middle.height()) as f64;
        let mean = |c: usize| (sums[c] as f64 * (1.0 / count)) as u8;
        let found = [mean(2), mean(1), mean(0)];
        teams[index / 5][index % 5] = found;
        let distance: i32 = found
            .iter()
            .zip(PLAYER_COLORS[index])
            .map(|(&a, b)| (i32::from(a) - i32::from(b)).pow(2))
            .sum();
        let similarity = 1.0 - f64::from(distance).sqrt() / 442.0;
        matches += u32::from(similarity > 0.8);
        similarity
    });
    let [radiant, dire] = teams;
    let average_similarity = similarities.iter().sum::<f64>() / 10.0;
    ColorBars {
        match_score: f64::from(matches) / 10.0,
        colors: Some(DetectedColors { radiant, dire, similarities, average_similarity }),
    }
}

/// The candidates of some slots, `get_top_hero_matches` for each.
fn candidates(
    correlator: &Correlator,
    templates: &Templates,
    bar: Bar,
    frame: &Image,
    slots: &[usize],
) -> Vec<Vec<Candidate>> {
    let mut scratch = correlator.scratch();
    let prepared: Vec<_> = slots
        .iter()
        .map(|&index| {
            let face = bar.icon_face(frame, matching::slot(index));
            let icon = filter::gaussian5(&resize::linear(&face, WIDTH, HEIGHT));
            correlator.slot(&icon, Method::Correlation, &mut scratch)
        })
        .collect();
    let prepared: Vec<_> = prepared.iter().collect();
    let mut found = vec![Vec::new(); slots.len()];
    for (portrait, variant) in templates.variants.iter().enumerate() {
        correlator.scores(&variant.portrait, &prepared, &mut scratch, |slot, score| {
            if score >= 0.4 {
                found[slot].push(Candidate { portrait, score });
            }
        });
    }
    found.into_iter().map(|all| matching::best(all, 5)).collect()
}

impl Recognizer {
    /// `process_frame_for_heroes`. With `improve_over`, only slots that do better than the
    /// given score are returned, and nothing is read for the others.
    pub(crate) fn strategy_heroes(
        &self,
        frame: &Image,
        debug: bool,
        improve_over: Option<&[(Slot, f64)]>,
    ) -> Vec<Hero> {
        let Some(bar) = Bar::of(frame) else {
            return Vec::new();
        };
        let to_beat = |slot: Slot| {
            improve_over
                .and_then(|scores| scores.iter().find(|(weak, _)| *weak == slot))
                .map(|&(_, score)| score)
        };

        let mut slots = vec![Vec::new(); 10];
        let mut unmatched: Vec<usize> = (0..10).collect();
        let templates = &self.templates;
        if improve_over.is_some() && !debug {
            // If no weak slot can improve, the others need not be matched.
            let weak: Vec<usize> =
                (0..10).filter(|&i| to_beat(matching::slot(i)).is_some()).collect();
            let found = candidates(&self.correlator, templates, bar, frame, &weak);
            let improves = weak.iter().zip(&found).any(|(&index, found)| {
                found.first().is_some_and(|c| Some(c.score) > to_beat(matching::slot(index)))
            });
            if !improves {
                return Vec::new();
            }
            for (&index, found) in weak.iter().zip(found) {
                slots[index] = found;
            }
            unmatched.retain(|index| !weak.contains(index));
        }
        let found = candidates(&self.correlator, templates, bar, frame, &unmatched);
        for (index, found) in unmatched.into_iter().zip(found) {
            slots[index] = found;
        }

        let chosen = matching::without_duplicates(&slots, |candidate| {
            let variant = &templates.variants[candidate.portrait];
            (templates.heroes[variant.hero].id, variant.variant.as_str())
        });
        let mut heroes: Vec<Hero> = chosen
            .into_iter()
            .map(|(index, candidate)| {
                let variant = &templates.variants[candidate.portrait];
                let (team, position) = matching::slot(index);
                Hero {
                    variant: Some(variant.variant.clone()),
                    match_score: candidate.score,
                    ..templates.hero(variant.hero, team, position)
                }
            })
            .collect();
        if improve_over.is_some() {
            // A slot that was not asked for has nothing to beat it with.
            heroes.retain(|hero| {
                to_beat((hero.team, hero.position)).is_some_and(|score| hero.match_score > score)
            });
        }

        let slots: Vec<Slot> = heroes.iter().map(|hero| (hero.team, hero.position)).collect();
        for (hero, name) in heroes.iter_mut().zip(self.player_names(bar, frame, &slots)) {
            hero.player_name = name;
        }
        let boxes = rank_boxes(&self.settings, frame.width(), frame.height());
        for hero in &mut heroes {
            let slot = (hero.team, hero.position);
            let banner = bar.rank_banner(frame, slot);
            hero.rank_banner_shape = Some([banner.height(), banner.width()]);
            let index = usize::from(hero.position) + if hero.team == Team::Dire { 5 } else { 0 };
            let read = match self.ranks().and_then(|reader| reader.read(frame, boxes[index])) {
                Some(rank) => Some((rank, format!("Rank {rank}"))),
                None => banner_text(&banner),
            };
            // A debug request drops a rank of 0.
            if let Some((rank, text)) = read.filter(|&(rank, _)| !debug || rank != 0) {
                hero.rank = Some(rank);
                hero.rank_text = Some(text);
            }
        }
        heroes
    }

    pub(crate) fn ranks(&self) -> Option<&RankReader> {
        self.ranks.as_ref()
    }
}

/// `extract_rank_text`, for a badge that the font reader declines.
fn banner_text(banner: &Image) -> Option<(u32, String)> {
    const OPTIONS: Options = Options {
        variables: &[
            ("tessedit_char_whitelist", "RankАНГ0123456789 "),
            ("tessedit_char_blacklist", ":;,./\\|"),
        ],
        ..Options::line("eng")
    };
    let gray = color::gray(banner);
    let first = ocr::text(&color::adjust_levels(&gray), OPTIONS)?;
    text::read_banner(&first, || ocr::text(&gray, OPTIONS))
}
