//! Tesseract as `pytesseract` runs it. Python starts one process for a list of images, so one
//! engine reads one list, with the settings in the order the command line applies them. An
//! engine is not kept between lists: the service is idle most of the time, and the engine
//! learns words from the pages it has read, which would change later results.
//!
//! An image carries no resolution here, as in the files that Python writes, so Tesseract
//! assumes 70 dpi and then estimates one from the text.

use tesseract::{PageSegMode, Tesseract};

use crate::Image;

/// What the command line of one `tesseract` process says.
#[derive(Clone, Copy)]
pub struct Options {
    pub language: &'static str,
    pub mode: PageSegMode,
    pub variables: &'static [(&'static str, &'static str)],
}

impl Options {
    /// `--oem 3 --psm 7`
    pub const fn line(language: &'static str) -> Self {
        Self { language, mode: PageSegMode::PsmSingleLine, variables: &[] }
    }
}

/// A word of a page and its confidence, which `pytesseract` cuts to a whole number.
pub type Word = (String, i32);

struct Engine {
    options: Options,
    tesseract: Option<Tesseract>,
}

impl Engine {
    fn new(options: Options) -> Self {
        Self { options, tesseract: None }
    }

    fn open(&self) -> Option<Tesseract> {
        let mut tesseract = Tesseract::new(None, Some(self.options.language)).ok()?;
        // Tesseract's warnings, which `pytesseract` swallows.
        for &(name, value) in [("debug_file", "/dev/null")].iter().chain(self.options.variables) {
            tesseract = tesseract.set_variable(name, value).ok()?;
        }
        tesseract.set_page_seg_mode(self.options.mode);
        Some(tesseract)
    }

    /// Recognizes a gray image and takes `output` from the engine.
    fn read<T>(
        &mut self,
        image: &Image,
        output: impl FnOnce(&mut Tesseract) -> Option<T>,
    ) -> Option<T> {
        let tesseract = match self.tesseract.take() {
            Some(tesseract) => tesseract,
            None => self.open()?,
        };
        let width = i32::try_from(image.width()).ok()?;
        let height = i32::try_from(image.height()).ok()?;
        let mut tesseract =
            tesseract.set_frame(image.data(), width, height, 1, width).ok()?.recognize().ok()?;
        let result = output(&mut tesseract);
        self.tesseract = Some(tesseract);
        result
    }
}

/// `image_to_data` for a list of gray images: the words of each, or `None` where one could
/// not be read.
pub fn words<'a>(
    images: impl IntoIterator<Item = &'a Image>,
    options: Options,
) -> Vec<Option<Vec<Word>>> {
    let mut engine = Engine::new(options);
    images
        .into_iter()
        .map(|image| {
            let table = engine.read(image, |tesseract| tesseract.get_tsv_text(0).ok())?;
            Some(table.lines().filter_map(word).collect())
        })
        .collect()
}

/// `image_to_string` for one gray image.
pub fn text(image: &Image, options: Options) -> Option<String> {
    Engine::new(options).read(image, |tesseract| tesseract.get_text().ok())
}

/// The word of a TSV row, if the row is one with text.
fn word(row: &str) -> Option<Word> {
    let mut columns = row.split('\t').skip(10);
    let confidence: f64 = columns.next()?.parse().ok()?;
    let text = columns.next()?;
    (!text.trim().is_empty()).then(|| (text.to_owned(), confidence as i32))
}
