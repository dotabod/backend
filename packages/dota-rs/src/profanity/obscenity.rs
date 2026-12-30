//! The `obscenity` package with its English words. Its patterns may start and end with `|` for a
//! word boundary, and hold `[x]` for something optional and `?` for any character.

use std::cell::LazyCell;
use std::sync::LazyLock;

use super::forms::{is_word, Characters};
use super::DATA;
use crate::words::section;

struct Lists {
    characters: Characters,
    /// Each with the letters that a text needs to match it.
    patterns: Vec<(u32, &'static str)>,
    allowed: &'static str,
}

static LISTS: LazyLock<Lists> = LazyLock::new(|| Lists {
    characters: Characters::new("obscenity-characters"),
    patterns: section(DATA, "obscenity-patterns")
        .lines()
        .map(|pattern| {
            let after_optional = |part: &'static str| part.split_once(']').map_or(part, |(_, p)| p);
            (letters(pattern.split('[').flat_map(|part| after_optional(part).chars())), pattern)
        })
        .collect(),
    allowed: section(DATA, "obscenity-allowed"),
});

/// One bit for each letter from a to z.
fn letters(characters: impl Iterator<Item = char>) -> u32 {
    characters
        .filter(char::is_ascii_lowercase)
        .fold(0, |letters, letter| letters | 1 << (u32::from(letter) - u32::from('a')))
}

/// A simplified text, and where each of its characters was in the original.
#[derive(Default)]
struct Simplified {
    characters: Vec<char>,
    origins: Vec<usize>,
}

impl Simplified {
    /// `limit` says how often a character may follow itself.
    fn new(text: &str, map: impl Fn(char) -> char, limit: impl Fn(char) -> usize) -> Self {
        let mut simplified = Self::default();
        let mut last = None;
        let mut run = 0;
        for (origin, character) in text.chars().map(map).enumerate() {
            run = if last == Some(character) { run + 1 } else { 1 };
            last = Some(character);
            if run <= limit(character) {
                simplified.characters.push(character);
                simplified.origins.push(origin);
            }
        }
        simplified
    }

    /// The first and last character in the original.
    fn span(&self, start: usize, end: usize) -> (usize, usize) {
        (self.origins[start], self.origins[end - 1])
    }

    fn is_boundary(&self, at: usize) -> bool {
        let is_word_at = |at: usize| self.characters.get(at).is_some_and(|c| is_word(*c));
        at.checked_sub(1).is_some_and(is_word_at) != is_word_at(at)
    }

    /// Where a match of the pattern that starts at `at` ends.
    fn find_end(&self, pattern: &str, at: usize) -> Option<usize> {
        let mut characters = pattern.chars();
        match characters.next() {
            None => Some(at),
            Some('|') => {
                self.is_boundary(at).then(|| self.find_end(characters.as_str(), at)).flatten()
            }
            Some('[') => {
                let (optional, rest) = characters.as_str().split_once(']')?;
                let with = self.skip(optional, at).and_then(|at| self.find_end(rest, at));
                with.or_else(|| self.find_end(rest, at))
            }
            Some(character) => {
                let at = self.skip(character.encode_utf8(&mut [0; 4]), at)?;
                self.find_end(characters.as_str(), at)
            }
        }
    }

    fn skip(&self, expected: &str, at: usize) -> Option<usize> {
        let mut found = self.characters[at..].iter();
        let matches = expected.chars().all(|expected| {
            found.next().is_some_and(|found| match expected {
                // JavaScript counts characters outside the basic plane as two.
                '?' => found.len_utf16() == 1,
                expected => *found == expected,
            })
        });
        matches.then_some(at + expected.len())
    }
}

pub fn is_obscene(text: &str) -> bool {
    let lists = &*LISTS;
    let map = |c| lists.characters.get(c).unwrap_or(c.to_ascii_lowercase());
    let limit = |c| if matches!(c, 'b' | 'e' | 'o' | 'l' | 's' | 'g') { 2 } else { 1 };
    let simplified = Simplified::new(text, map, limit);
    let allowed = LazyCell::new(|| allowed_spans(text));
    let available = letters(simplified.characters.iter().copied());
    lists.patterns.iter().filter(|(needed, _)| needed & !available == 0).any(|(_, pattern)| {
        let mut start = 0;
        while start < simplified.characters.len() {
            start = match simplified.find_end(pattern, start) {
                Some(end) => {
                    let (first, last) = simplified.span(start, end);
                    if !allowed.iter().any(|(from, to)| *from <= first && last <= *to) {
                        return true;
                    }
                    end
                }
                None => start + 1,
            };
        }
        false
    })
}

/// Harmless words that contain an obscene one.
fn allowed_spans(text: &str) -> Vec<(usize, usize)> {
    let limit = |c| if c == ' ' { 1 } else { usize::MAX };
    let simplified = Simplified::new(text, |c| c.to_ascii_lowercase(), limit);
    let mut spans = Vec::new();
    for word in LISTS.allowed.lines() {
        let mut at = 0;
        while at < simplified.characters.len() {
            at = match simplified.skip(word, at) {
                Some(end) => {
                    spans.push(simplified.span(at, end));
                    end
                }
                None => at + 1,
            };
        }
    }
    spans
}
