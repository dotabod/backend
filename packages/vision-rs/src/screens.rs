//! The screens before the match, which are read by their text: the Team Draft, the All Pick
//! screen and the screens that Twitch shows instead of the game.

use tesseract::PageSegMode;

use crate::ocr::{Engines, Options, Word};
use crate::ops::{color, resize, round};
use crate::strategy::Bar;
use crate::{text, Captains, Draft, DraftLanes, Hero, Image, Layout, Recognizer, Settings, Team};

/// Left, top, right and bottom of a box, which may reach out of the frame.
pub type Area = (i64, i64, i64, i64);

/// The scale of a frame against the size that the settings are measured in.
fn scales(settings: &Settings, width: usize, height: usize) -> (f64, f64) {
    (
        width as f64 / settings.cards.base_width as f64,
        height as f64 / settings.cards.base_height as f64,
    )
}

fn scaled(value: i64, scale: f64) -> i64 {
    i64::from(round(value as f64 * scale))
}

/// `_compute_draft_name_boxes`
pub fn card_boxes(settings: &Settings, width: usize, height: usize) -> Vec<Area> {
    let cards = &settings.cards;
    let (sx, sy) = scales(settings, width, height);
    let top = scaled(cards.y_start, sy);
    let bottom = scaled(cards.y_end, sy);
    let gap = scaled(cards.gap, sx);
    let name_width = scaled(cards.name_width, sx);
    let start = scaled(cards.x_start, sx);
    (0..cards.names)
        .map(|i| start + i * (name_width + gap))
        .map(|x| (x, top, x + name_width, bottom))
        .collect()
}

/// Ten boxes of the All Pick top bar, Radiant first. `inset` narrows each from both sides.
fn top_bar_boxes(
    settings: &Settings,
    (width, height): (usize, usize),
    (top, bottom): (i64, i64),
    inset: (i64, i64),
) -> Vec<Area> {
    let bar = &settings.top_bar;
    let (sx, sy) = scales(settings, width, height);
    let (top, bottom) = (scaled(top, sy), scaled(bottom, sy));
    [bar.x_left, bar.x_right]
        .into_iter()
        .flat_map(|start| (0..5).map(move |i| start + i * bar.pitch))
        .map(|x| {
            let left = scaled(x + inset.0, sx);
            let right = scaled(x + bar.name_width - inset.1, sx);
            (left, top, right, bottom)
        })
        .collect()
}

/// `_compute_top_bar_name_boxes`
pub fn name_boxes(settings: &Settings, width: usize, height: usize) -> Vec<Area> {
    let bar = &settings.top_bar;
    top_bar_boxes(settings, (width, height), (bar.y_start, bar.y_end), (0, 0))
}

/// `_compute_top_bar_rank_boxes`
pub fn rank_boxes(settings: &Settings, width: usize, height: usize) -> Vec<Area> {
    let bar = &settings.top_bar;
    let inset = (bar.rank_inset_left, bar.rank_inset_right);
    top_bar_boxes(settings, (width, height), (bar.rank_y_start, bar.rank_y_end), inset)
}

/// The part of a box that is inside the frame, if any.
fn region(frame: &Image, (left, top, right, bottom): Area) -> Option<Image> {
    let (left, top) = (left.max(0), top.max(0));
    let right = right.min(frame.width() as i64);
    let bottom = bottom.min(frame.height() as i64);
    (right > left && bottom > top).then(|| {
        frame.crop(left as usize, top as usize, (right - left) as usize, (bottom - top) as usize)
    })
}

/// The text of a crop and how sure Tesseract is of it.
#[derive(Clone)]
struct Reading {
    text: Option<String>,
    confidence: f64,
}

/// `_best_ocr_read`: the surer of the reads of both polarities, then the longer one.
fn best_reading(pages: [Vec<Word>; 2]) -> Reading {
    let [first, second] = pages.map(|words| {
        let text: Vec<&str> = words.iter().map(|(word, _)| word.as_str()).collect();
        let sure: Vec<i32> = words.iter().map(|&(_, c)| c).filter(|&c| c > 0).collect();
        let confidence = if sure.is_empty() {
            0.0
        } else {
            f64::from(sure.iter().sum::<i32>()) / sure.len() as f64
        };
        (text.join(" ").trim().to_owned(), confidence)
    });
    let longer = second.0.chars().count() > first.0.chars().count();
    let better = second.1 > first.1 || (second.1 == first.1 && longer);
    let (text, confidence) = if better { second } else { first };
    let cleaned = text::clean_name(&text);
    Reading { text: (!cleaned.is_empty()).then_some(cleaned), confidence }
}

/// `_ocr_regions`: reads every crop as black on white and as white on black, all in one run.
fn read_regions(
    engines: &Engines,
    frame: &Image,
    boxes: &[Area],
    options: Options,
    upscale: usize,
) -> Vec<Option<Reading>> {
    let images: Vec<Option<[Image; 2]>> = boxes
        .iter()
        .map(|&area| {
            let mut crop = region(frame, area)?;
            if upscale != 1 {
                crop = resize::cubic_scaled(&crop, upscale);
            }
            let binary = color::threshold(&color::adjust_levels(&color::gray(&crop)), 150, false);
            let inverted = color::invert(&binary);
            Some([binary, inverted])
        })
        .collect();
    let mut pages = engines.words(images.iter().flatten().flatten(), options).into_iter();
    images
        .iter()
        .map(|image| {
            image.as_ref()?;
            let (first, second) = (pages.next()?, pages.next()?);
            Some(best_reading([first?, second?]))
        })
        .collect()
}

/// `_ocr_name_boxes`
fn read_name_boxes(engines: &Engines, frame: &Image, boxes: &[Area]) -> Vec<Option<String>> {
    read_regions(engines, frame, boxes, Options::line("eng+rus"), 1)
        .into_iter()
        .map(|reading| reading.and_then(|r| r.text))
        .collect()
}

/// Names that are neither unreadable nor the noise of empty slots.
fn score(names: &[Option<String>]) -> usize {
    names
        .iter()
        .flatten()
        .filter(|name| text::is_plausible_name(name) && !text::is_noise(name))
        .count()
}

impl Recognizer {
    /// `_read_draft_names`: the names of whichever draft layout reads better. The top bar
    /// list is by slot, the list of cards is not.
    pub(crate) fn draft_names(&self, frame: &Image) -> (Vec<Option<String>>, Layout) {
        let (width, height) = (frame.width(), frame.height());
        let cards =
            read_name_boxes(&self.engines, frame, &card_boxes(&self.settings, width, height));
        let card_score = score(&cards);
        if card_score >= 8 {
            return (cards, Layout::Cards);
        }
        let top = read_name_boxes(&self.engines, frame, &name_boxes(&self.settings, width, height));
        if score(&top) > card_score {
            (top, Layout::TopBar)
        } else {
            (cards, Layout::Cards)
        }
    }

    /// `isFrameDraft` and `processDraft`
    pub(crate) fn read_draft(&self, frame: &Image) -> Option<Draft> {
        let (names, layout) = self.draft_names(frame);
        let boxes = match layout {
            Layout::TopBar => 10,
            Layout::Cards => usize::try_from(self.settings.cards.names).unwrap_or(0),
        };
        let names: Vec<Option<String>> = names
            .into_iter()
            .map(|name| name.filter(|name| text::is_plausible_name(name)))
            .collect();
        if names.iter().flatten().count() < (boxes / 2).max(3) {
            return None;
        }
        let Some(bar) = Bar::of(frame) else {
            let captains = Captains { radiant: None, dire: None };
            return Some(Draft { is_draft: true, captains, lanes: None });
        };
        let captains = self.read_captains(bar, frame);
        // The top bar has all ten by slot. The cards lack the captains.
        let mut order = match layout {
            Layout::TopBar => names.clone(),
            Layout::Cards => [captains.radiant.clone(), captains.dire.clone()]
                .into_iter()
                .chain(names.iter().cloned())
                .collect(),
        };
        order.resize(10, None);
        let lanes = DraftLanes {
            draft_lane_names: names,
            draft_name_layout: layout,
            draft_player_order: order,
        };
        Some(Draft { is_draft: true, captains, lanes: Some(lanes) })
    }

    pub(crate) fn read_captains(&self, bar: Bar, frame: &Image) -> Captains {
        let name = |team| self.player_names(bar, frame, &[(team, 0)]).pop().flatten();
        Captains { radiant: name(Team::Radiant), dire: name(Team::Dire) }
    }

    /// `_read_top_bar_ranks`
    fn top_bar_ranks(&self, frame: &Image) -> Vec<Option<u32>> {
        const OPTIONS: Options =
            Options { whitelist: "RankРрАаНнГг0123456789 ", ..Options::line("eng+rus") };
        let boxes = rank_boxes(&self.settings, frame.width(), frame.height());
        let mut ranks: Vec<Option<u32>> = boxes
            .iter()
            .map(|&area| {
                region(frame, area)?;
                self.ranks.as_ref()?.read(frame, area)
            })
            .collect();
        let missing: Vec<usize> = (0..boxes.len()).filter(|&i| ranks[i].is_none()).collect();
        let areas: Vec<Area> = missing.iter().map(|&i| boxes[i]).collect();
        // The text is small, so it is enlarged for Tesseract.
        for (i, reading) in
            missing.into_iter().zip(read_regions(&self.engines, frame, &areas, OPTIONS, 4))
        {
            ranks[i] = reading.and_then(|reading| {
                let text = reading.text?;
                let minimum = self.settings.rank_min_confidence;
                text::top_bar_rank(&text, reading.confidence, minimum)
            });
        }
        ranks
    }

    /// `_read_pick_screen_roster`
    pub(crate) fn read_pick_screen(&self, frame: &Image) -> Option<Vec<Hero>> {
        let (names, layout) = self.draft_names(frame);
        let named = names.iter().flatten().count();
        if layout != Layout::TopBar
            || i64::try_from(named).is_ok_and(|n| n < self.settings.min_pick_screen_slots)
        {
            return None;
        }
        let ranks = self.top_bar_ranks(frame);
        let heroes: Vec<Hero> = names
            .into_iter()
            .zip(ranks)
            .enumerate()
            .filter(|(_, (name, rank))| name.is_some() || rank.is_some())
            .map(|(index, (player_name, rank))| {
                let (team, position) = crate::matching::slot(index);
                Hero {
                    player_name,
                    rank,
                    detection_source: Some("pick_screen"),
                    ..Hero::unknown(team, position)
                }
            })
            .collect();
        (!heroes.is_empty()).then_some(heroes)
    }
}

/// `is_preparing_screen`
pub fn is_preparing(engines: &Engines, frame: &Image) -> bool {
    let gray = color::gray(frame);
    let count = gray.data().len() as f64;
    let mean = gray.data().iter().map(|&v| f64::from(v)).sum::<f64>() / count;
    let variance = gray.data().iter().map(|&v| (f64::from(v) - mean).powi(2)).sum::<f64>() / count;
    if mean < 30.0 || variance.sqrt() < 25.0 {
        return true;
    }
    let bright = color::threshold(&color::gray(&color::brighten(frame)), 150, false);
    let options = Options { mode: PageSegMode::PsmAuto, ..Options::line("eng") };
    let text = engines.text(&bright, options).unwrap_or_default().to_lowercase();
    let phrases = [
        "preparing",
        "stream will begin",
        "about to begin",
        "starting soon",
        "ad break",
        "advertisement",
    ];
    if phrases.iter().any(|phrase| text.contains(phrase)) {
        return true;
    }
    // Twitch purple.
    let purple = frame
        .data()
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|pixel| {
            let [hue, saturation, value] = color::hsv(pixel[0], pixel[1], pixel[2]);
            (120..=150).contains(&hue) && saturation >= 50 && value >= 50
        })
        .count();
    purple as f64 / (frame.width() * frame.height()) as f64 * 100.0 > 15.0
}
