use crate::{Image, Settings};

/// A hero as `hero_data.json` lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct HeroInfo {
    pub id: i64,
    pub name: Option<String>,
    pub localized_name: Option<String>,
}

/// A hero added to [`Templates`].
#[derive(Debug, Clone, Copy)]
pub struct HeroKey(usize);

/// The portraits to compare slots with, prepared once. Add the heroes in the order of
/// `hero_data.json`: on equal scores the first one wins.
pub struct Templates {
    color_correction: bool,
    heroes: Vec<HeroInfo>,
}

impl Templates {
    pub fn new(settings: &Settings) -> Self {
        Self { color_correction: settings.color_correction, heroes: Vec::new() }
    }

    pub fn add_hero(&mut self, hero: HeroInfo) -> HeroKey {
        self.heroes.push(hero);
        HeroKey(self.heroes.len() - 1)
    }

    /// A portrait of one variant listed in `hero_data.json`, decoded to BGR as `cv2.imread`
    /// does. It is compared with the slots of the strategy panel.
    pub fn add_variant(&mut self, hero: HeroKey, variant: &str, portrait: &Image) {
        todo!("{} {variant} {portrait:?} {}", hero.0, self.color_correction)
    }

    /// A portrait for the in-game bar. Python takes every file `<hero id>_*.png` of the
    /// portrait folder, in name order.
    pub fn add_portrait(&mut self, hero: HeroKey, portrait: &Image) {
        todo!("{} {portrait:?}", hero.0)
    }

    pub fn is_empty(&self) -> bool {
        self.heroes.is_empty()
    }
}
