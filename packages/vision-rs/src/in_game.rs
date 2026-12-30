//! The small top bar of a running match, `process_frame_for_in_game_heroes`.

use crate::matching::{self, Candidate};
use crate::ops::correlate::{Method, HEIGHT, WIDTH};
use crate::ops::{resize, warp};
use crate::{Hero, Image, Recognizer, Team};

const HERO_WIDTH: usize = 60;
const HERO_HEIGHT: usize = 35;
const TOP: usize = 5;
const PITCH: usize = 62;
/// From the middle of the frame to the icons, on each side of the clock.
const CLOCK: usize = 102;
const SKEW: f32 = 5.0;

/// The icons with their slant taken out, Radiant first.
fn icons(frame: &Image) -> Option<Vec<Image>> {
    if frame.width() < 10 * PITCH + 2 * CLOCK || frame.height() < TOP + HERO_HEIGHT {
        return None;
    }
    let center = frame.width() / 2;
    let (width, height) = (HERO_WIDTH as f32, HERO_HEIGHT as f32);
    let upright = [[0.0, 0.0], [width, 0.0], [width, height], [0.0, height]];
    let icons = (0..10).map(|index| {
        let (team, position) = matching::slot(index);
        let position = usize::from(position);
        let (x, skew) = match team {
            Team::Radiant => (center - CLOCK - (5 - position) * PITCH, SKEW),
            Team::Dire => (center + CLOCK + position * PITCH, -SKEW),
        };
        let (x, top) = (x as f32, TOP as f32);
        let slanted = [
            [x, top],
            [x + width, top],
            [x + width + skew, top + height],
            [x + skew, top + height],
        ];
        let matrix = warp::perspective_transform(slanted, upright);
        warp::warp_perspective(frame, &matrix, HERO_WIDTH, HERO_HEIGHT)
    });
    Some(icons.collect())
}

impl Recognizer {
    pub(crate) fn in_game_heroes(&self, frame: &Image) -> Vec<Hero> {
        let templates = &self.templates;
        let Some(icons) = icons(frame).filter(|_| !templates.portraits.is_empty()) else {
            return Vec::new();
        };
        let mut scratch = self.correlator.scratch();
        let prepared: Vec<_> = icons
            .iter()
            .map(|icon| {
                let icon = resize::linear(icon, WIDTH, HEIGHT);
                self.correlator.slot(&icon, Method::Coefficient, &mut scratch)
            })
            .collect();
        let prepared: Vec<_> = prepared.iter().collect();
        let mut found = vec![Vec::new(); prepared.len()];
        for (portrait, (_, template)) in templates.portraits.iter().enumerate() {
            self.correlator.scores(template, &prepared, &mut scratch, |slot, score| {
                found[slot].push(Candidate { portrait, score });
            });
        }
        let slots: Vec<_> = found.into_iter().map(|all| matching::best(all, 3)).collect();
        let hero = |candidate: Candidate| templates.portraits[candidate.portrait].0;
        matching::without_duplicates(&slots, |candidate| templates.heroes[hero(candidate)].id)
            .into_iter()
            .map(|(index, candidate)| {
                let (team, position) = matching::slot(index);
                Hero {
                    variant: Some(String::new()),
                    match_score: candidate.score,
                    ..templates.hero(hero(candidate), team, position)
                }
            })
            .collect()
    }
}
