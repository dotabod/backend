//! Player names in the top bar of the strategy panel, `_player_names`.

use crate::matching::Slot;
use crate::ocr::{Options, Word};
use crate::strategy::Bar;
use crate::{text, Image, Recognizer};

/// The words as one name, and the mean confidence of all of them.
fn read(words: &[Word]) -> Option<(String, f64)> {
    if words.is_empty() {
        return None;
    }
    let name: Vec<&str> =
        words.iter().filter(|(_, confidence)| *confidence > 0).map(|(w, _)| w.as_str()).collect();
    let total: i32 = words.iter().map(|(_, confidence)| confidence).sum();
    Some((name.join(" ").trim().to_owned(), f64::from(total) / words.len() as f64))
}

impl Recognizer {
    /// The name of each slot. All are read as English, and those that are unsure also as
    /// Russian.
    pub(crate) fn player_names(
        &self,
        bar: Bar,
        frame: &Image,
        slots: &[Slot],
    ) -> Vec<Option<String>> {
        let images: Vec<Image> = slots.iter().map(|&slot| bar.name_image(frame, slot)).collect();
        if images.is_empty() {
            return Vec::new();
        }
        let english: Vec<_> = self
            .engines
            .words(&images, Options::line("eng"))
            .into_iter()
            .map(|words| words.as_deref().and_then(read))
            .collect();
        let unsure: Vec<usize> = (0..images.len())
            .filter(|&i| english[i].as_ref().is_none_or(|(_, confidence)| *confidence < 60.0))
            .collect();
        let mut russian = vec![None; images.len()];
        if !unsure.is_empty() {
            let pages =
                self.engines.words(unsure.iter().map(|&i| &images[i]), Options::line("rus"));
            for (i, words) in unsure.into_iter().zip(pages) {
                russian[i] = words.as_deref().and_then(read);
            }
        }

        images
            .iter()
            .zip(english)
            .zip(russian)
            .map(|((image, english), russian)| {
                let mut name = match (english, russian) {
                    (Some((_, sure)), Some((name, surer))) if surer > sure => name,
                    (Some((name, _)), _) => name,
                    (None, russian) => russian.map(|(name, _)| name).unwrap_or_default(),
                };
                if name.is_empty() {
                    name = self.engines.text(image, Options::line("eng+rus"))?;
                }
                let name = text::clean_name(&name);
                (name.chars().count() >= 2).then_some(name)
            })
            .collect()
    }
}
