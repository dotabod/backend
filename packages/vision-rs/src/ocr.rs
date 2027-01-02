//! Tesseract as `pytesseract` runs it.
//!
//! Python starts a process for each list of images. Here one engine per language is opened
//! when first needed and kept, because opening one costs more CPU than most reads. A kept
//! engine reads what a new one does, and the three hold about 20 MB while idle.
//!
//! An image carries no resolution here, as in the files that Python writes, so Tesseract
//! assumes 70 dpi and then estimates one from the text.

use std::sync::{Mutex, PoisonError};

use dotabod_common::log;
use serde_json::json;
use tesseract::{PageSegMode, Tesseract};

use crate::Image;

/// What the command line of one `tesseract` process says.
#[derive(Clone, Copy)]
pub struct Options {
    pub language: &'static str,
    pub mode: PageSegMode,
    /// Empty allows every character.
    pub whitelist: &'static str,
    pub blacklist: &'static str,
}

impl Options {
    /// `--oem 3 --psm 7`
    pub const fn line(language: &'static str) -> Self {
        Self { language, mode: PageSegMode::PsmSingleLine, whitelist: "", blacklist: "" }
    }
}

/// A word of a page and its confidence, which `pytesseract` cuts to a whole number.
pub type Word = (String, i32);

/// The engines that are not in use.
#[derive(Default)]
pub struct Engines {
    idle: Mutex<Vec<(&'static str, Tesseract)>>,
}

impl Engines {
    /// `image_to_data` for a list of gray images: the words of each, or `None` where one
    /// could not be read.
    pub fn words<'a>(
        &self,
        images: impl IntoIterator<Item = &'a Image>,
        options: Options,
    ) -> Vec<Option<Vec<Word>>> {
        images
            .into_iter()
            .map(|image| {
                let table = self.read(image, options, |engine| engine.get_tsv_text(0).ok())?;
                Some(table.lines().filter_map(word).collect())
            })
            .collect()
    }

    /// `image_to_string` for one gray image.
    pub fn text(&self, image: &Image, options: Options) -> Option<String> {
        self.read(image, options, |engine| engine.get_text().ok())
    }

    /// Recognizes a gray image and takes `output` from the engine.
    fn read<T>(
        &self,
        image: &Image,
        options: Options,
        output: impl FnOnce(&mut Tesseract) -> Option<T>,
    ) -> Option<T> {
        let width = i32::try_from(image.width()).ok()?;
        let height = i32::try_from(image.height()).ok()?;
        let mut engine = self.take(options)?;
        engine = engine.set_frame(image.data(), width, height, 1, width).ok()?.recognize().ok()?;
        let result = output(&mut engine);
        self.put(options.language, engine);
        result
    }

    /// An engine for the language, set up for `options`. A failed one is not put back.
    fn take(&self, options: Options) -> Option<Tesseract> {
        let kept = {
            let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
            let found = idle.iter().position(|(language, _)| *language == options.language);
            found.map(|index| idle.swap_remove(index).1)
        };
        let engine = match kept {
            Some(engine) => engine,
            None => open(options.language)?,
        };
        let mut engine = engine
            .set_variable("tessedit_char_whitelist", options.whitelist)
            .ok()?
            .set_variable("tessedit_char_blacklist", options.blacklist)
            .ok()?;
        engine.set_page_seg_mode(options.mode);
        Some(engine)
    }

    /// Keeps one engine per language. A second one, opened while the first was in use, is
    /// closed.
    fn put(&self, language: &'static str, engine: Tesseract) {
        let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if idle.iter().all(|(held, _)| *held != language) {
            idle.push((language, engine));
        }
    }
}

fn open(language: &str) -> Option<Tesseract> {
    let engine = Tesseract::new(None, Some(language))
        .inspect_err(|error| {
            // Without this a missing model would only show as names that are never read.
            let fields = json!({ "language": language, "error": error.to_string() });
            log::warn("Tesseract could not be started", fields);
        })
        .ok()?;
    silence(engine)
}

/// Drops Tesseract's own warnings, as `pytesseract` does. The setting belongs to the whole
/// process, so two threads must not write it at once.
fn silence(engine: Tesseract) -> Option<Tesseract> {
    static DONE: Mutex<bool> = Mutex::new(false);
    let mut done = DONE.lock().unwrap_or_else(PoisonError::into_inner);
    if *done {
        return Some(engine);
    }
    let engine = engine.set_variable("debug_file", "/dev/null").ok()?;
    *done = true;
    Some(engine)
}

/// The word of a TSV row, if the row is one with text.
fn word(row: &str) -> Option<Word> {
    let mut columns = row.split('\t').skip(10);
    let confidence: f64 = columns.next()?.parse().ok()?;
    let text = columns.next()?;
    (!text.trim().is_empty()).then(|| (text.to_owned(), confidence as i32))
}
