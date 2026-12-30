//! Tells languages apart by how often they use each three letters. Port of the `franc` package,
//! as far as needed for text without letters from other scripts than Latin.

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::LazyLock;

use super::DATA;
use crate::commands::parse::is_space;
use crate::words::{section, Lines};

const MAX_LENGTH: usize = 2048;
/// How many trigrams are known for each language, from the most to the least common.
const RANKS: usize = 300;

struct Model {
    scripts: Vec<(&'static str, Vec<RangeInclusive<u32>>)>,
    languages: Vec<&'static str>,
    trigrams: Lines,
}

static MODEL: LazyLock<Model> = LazyLock::new(|| {
    let read_range = |range: &str| {
        let (from, to) = range.split_once('-')?;
        Some(u32::from_str_radix(from, 16).ok()?..=u32::from_str_radix(to, 16).ok()?)
    };
    let read_script = |line: &'static str| {
        let (name, ranges) = line.split_once(' ').unwrap_or((line, ""));
        (name, ranges.split(' ').filter_map(read_range).collect())
    };
    Model {
        scripts: section(DATA, "scripts").lines().map(read_script).collect(),
        languages: section(DATA, "languages").lines().collect(),
        trigrams: Lines::new(DATA, "trigrams"),
    }
});

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Language {
    Unknown,
    /// Also Scots, which short English messages are often taken for.
    English,
    Other,
}

pub fn detect(text: &str) -> Language {
    let mut units = 0;
    let end = text.char_indices().find(|(_, character)| {
        units += character.len_utf16();
        units > MAX_LENGTH
    });
    let text = end.map_or(text, |(at, _)| &text[..at]);
    if units < 3 {
        return Language::Unknown;
    }
    match top_script(text) {
        None => Language::Unknown,
        Some("Latin") => closest(text),
        Some(_) => Language::Other,
    }
}

/// The script of most characters. The first one in the list wins a tie.
fn top_script(text: &str) -> Option<&'static str> {
    let mut top = (None, 0);
    for (name, ranges) in &MODEL.scripts {
        let is_in =
            |character: &char| ranges.iter().any(|range| range.contains(&u32::from(*character)));
        let count = text.chars().filter(is_in).count();
        if count > top.1 {
            top = (Some(*name), count);
        }
    }
    top.0
}

fn closest(text: &str) -> Language {
    let Model { languages, trigrams, .. } = &*MODEL;
    // A trigram that a language does not know adds the same distance to all of them, so only
    // count how much nearer the known ones are.
    let mut nearer = vec![0; languages.len()];
    for (trigram, count) in count_trigrams(text) {
        let known = trigrams.after(&format!("{}\t", String::from_iter(trigram)));
        for code in known.unwrap_or_default().as_bytes().as_chunks::<3>().0 {
            let code = code.iter().fold(0, |sum, digit| {
                sum * 36 + char::from(*digit).to_digit(36).unwrap_or_default() as usize
            });
            nearer[code / RANKS] += RANKS as isize - (code % RANKS + 1).abs_diff(count) as isize;
        }
    }
    let mut best = 0;
    for (language, distance) in nearer.iter().enumerate() {
        if *distance > nearer[best] {
            best = language;
        }
    }
    if matches!(languages[best], "eng" | "sco") {
        Language::English
    } else {
        Language::Other
    }
}

fn count_trigrams(text: &str) -> HashMap<[char; 3], usize> {
    let is_gap = |character: char| is_space(character) || ('!'..='@').contains(&character);
    let words: Vec<_> = text.split(is_gap).filter(|word| !word.is_empty()).collect();
    let padded: Vec<_> = format!(" {} ", words.join(" ").to_lowercase()).chars().collect();
    let mut counts = HashMap::new();
    for trigram in padded.array_windows() {
        *counts.entry(*trigram).or_default() += 1;
    }
    counts
}
