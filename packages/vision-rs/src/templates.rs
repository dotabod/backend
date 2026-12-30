use crate::ops::correlate::{Method, Portrait, HEIGHT, WIDTH};
use crate::ops::{color, filter, resize};
use crate::{Hero, Image, Settings, Team};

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

pub(crate) struct Variant {
    pub hero: usize,
    pub variant: String,
    pub portrait: Portrait,
}

/// The portraits to compare slots with, prepared once. Add the heroes in the order of
/// `hero_data.json`: on equal scores the first one wins.
pub struct Templates {
    color_correction: bool,
    pub(crate) heroes: Vec<HeroInfo>,
    /// For the strategy panel.
    pub(crate) variants: Vec<Variant>,
    /// For the in-game bar, with the index of the hero.
    pub(crate) portraits: Vec<(usize, Portrait)>,
}

impl Templates {
    pub fn new(settings: &Settings) -> Self {
        Self {
            color_correction: settings.color_correction,
            heroes: Vec::new(),
            variants: Vec::new(),
            portraits: Vec::new(),
        }
    }

    pub fn add_hero(&mut self, hero: HeroInfo) -> HeroKey {
        self.heroes.push(hero);
        HeroKey(self.heroes.len() - 1)
    }

    /// A portrait of one variant listed in `hero_data.json`, decoded to BGR as `cv2.imread`
    /// does. It is compared with the slots of the strategy panel.
    pub fn add_variant(&mut self, hero: HeroKey, variant: &str, portrait: &Image) {
        let loaded = self.load(portrait);
        let face = crate::strategy::face(&loaded);
        if face.data().is_empty() {
            return;
        }
        let pixels = filter::gaussian5(&resize::linear(&face, WIDTH, HEIGHT));
        self.variants.push(Variant {
            hero: hero.0,
            variant: variant.to_owned(),
            portrait: Portrait::new(pixels, Method::Correlation),
        });
    }

    /// A portrait for the in-game bar. Python takes every file `<hero id>_*.png` of the
    /// portrait folder, in name order.
    pub fn add_portrait(&mut self, hero: HeroKey, portrait: &Image) {
        if portrait.data().is_empty() {
            return;
        }
        let pixels = resize::linear(&self.load(portrait), WIDTH, HEIGHT);
        self.portraits.push((hero.0, Portrait::new(pixels, Method::Coefficient)));
    }

    /// What `load_image` does after decoding.
    fn load(&self, image: &Image) -> Image {
        if self.color_correction {
            color::lab_round_trip(image)
        } else {
            image.clone()
        }
    }

    /// A slot holding the hero at `index`.
    pub(crate) fn hero(&self, index: usize, team: Team, position: u8) -> Hero {
        let info = &self.heroes[index];
        Hero {
            hero_id: info.id,
            hero_name: info.name.clone(),
            hero_localized_name: info.localized_name.clone(),
            ..Hero::unknown(team, position)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.heroes.is_empty()
    }
}
