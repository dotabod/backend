//! Other ways to read a text, which undo common tricks. Port of `text-normalization.ts`.

use std::sync::LazyLock;

use super::DATA;
use crate::commands::parse::is_space;
use crate::words::section;

/// What some characters stand for.
pub struct Characters(Vec<(char, char)>);

impl Characters {
    /// Each line of the list is a character, followed by those that stand for it.
    pub fn new(name: &str) -> Self {
        let mut pairs: Vec<_> = section(DATA, name)
            .lines()
            .flat_map(|line| {
                let meaning = line.chars().next().unwrap_or_default();
                line.chars().skip(1).map(move |character| (character, meaning))
            })
            .collect();
        pairs.sort_unstable();
        pairs.shrink_to_fit();
        Self(pairs)
    }

    pub fn get(&self, character: char) -> Option<char> {
        let at = self.0.binary_search_by_key(&character, |(from, _)| *from).ok()?;
        Some(self.0[at].1)
    }

    pub fn or_same(&self, character: char) -> char {
        self.get(character).unwrap_or(character)
    }
}

static NORMALIZE: LazyLock<Characters> = LazyLock::new(|| Characters::new("normalize"));

pub struct Forms {
    pub text: String,
    pub lower: String,
    pub normalized: String,
    /// Normalized, without separators and repeated characters.
    pub prepared: String,
    /// ASCII letters, digits and spaces only.
    pub stripped: String,
    pub joined: String,
    pub unrepeated: String,
    /// The forms in which most lists are searched, without duplicates.
    pub common: Vec<String>,
}

impl Forms {
    pub fn new(text: &str, lower: String) -> Self {
        let suspicious = is_suspicious(text);
        let normalized = normalize(&lower);
        let prepared = if suspicious {
            without_repeats(&without_separators(&normalized), 3)
        } else {
            normalized.clone()
        };
        let stripped = strip(text);
        let compressed = without_repeats(text, 2);
        let mut common = vec![text.to_owned()];
        add(&mut common, lower.clone());
        if suspicious || compressed != text {
            for form in [&normalized, &prepared, &stripped, &compressed] {
                add(&mut common, form.clone());
            }
        }
        Self {
            joined: without_separators(&lower),
            unrepeated: without_repeats(&lower, 3),
            text: text.to_owned(),
            lower,
            normalized,
            prepared,
            stripped,
            common,
        }
    }
}

/// Adds a text unless it is there already.
pub fn add(texts: &mut Vec<String>, text: String) {
    if !texts.contains(&text) {
        texts.push(text);
    }
}

pub fn is_word(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// What `.` does not match.
pub fn ends_line(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Whether there are symbols, digits, a character three times in a row, or spaced out letters.
fn is_suspicious(text: &str) -> bool {
    let characters: Vec<_> = text.chars().collect();
    let is_odd = |c: &char| !is_word(*c) && !is_space(*c) || c.is_ascii_digit();
    characters.iter().any(is_odd)
        || characters.windows(3).any(|c| c[0] == c[1] && c[1] == c[2] && !ends_line(c[0]))
        || characters.windows(5).any(|c| {
            is_word(c[0]) && is_space(c[1]) && is_word(c[2]) && is_space(c[3]) && is_word(c[4])
        })
}

pub fn normalize(lower: &str) -> String {
    if !is_suspicious(lower) {
        return lower.to_owned();
    }
    lower.chars().map(|c| NORMALIZE.or_same(c)).collect::<String>().replace("vv", "w")
}

pub fn without_separators(text: &str) -> String {
    text.replace(|c| is_space(c) || matches!(c, '.' | '*' | '_' | '-'), "")
}

/// Shortens a character that is there at least `from` times in a row to a single one.
pub fn without_repeats(text: &str, from: usize) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(character) = rest.chars().next() {
        let after = rest.trim_start_matches(character);
        let run = &rest[..rest.len() - after.len()];
        let count = run.len() / character.len_utf8();
        if count >= from && !ends_line(character) {
            output.push(character);
        } else {
            output.push_str(run);
        }
        rest = after;
    }
    output
}

fn strip(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii_alphanumeric() || is_space(*c)).collect()
}

/// Compares like the flags `iu`. White space becomes a space or a line feed, so that `\s` and `.`
/// match what they match in JavaScript.
pub fn fold(text: &str) -> String {
    text.chars().map(fold_character).collect()
}

pub fn fold_character(character: char) -> char {
    if character.is_ascii_alphanumeric() {
        return character.to_ascii_lowercase();
    }
    if ends_line(character) {
        return '\n';
    }
    if is_space(character) {
        return ' ';
    }
    // The upper case of this one is an ordinary I, but the two are not equal.
    if character.is_ascii() || character == 'ı' {
        return character;
    }
    let upper = single(character.to_uppercase()).unwrap_or(character);
    single(upper.to_lowercase()).unwrap_or(character)
}

/// Compares like the flag `i` without `u`.
pub fn ignore_case(text: &str) -> String {
    let upper = |character: char| {
        if character.is_ascii() {
            return character.to_ascii_uppercase();
        }
        // This flag never makes a character equal to one in ASCII, or treats two as one.
        let upper = single(character.to_uppercase()).filter(|upper| !upper.is_ascii());
        upper.filter(|_| character.len_utf16() == 1).unwrap_or(character)
    };
    text.chars().map(upper).collect()
}

fn single(mut characters: impl Iterator<Item = char>) -> Option<char> {
    characters.next().filter(|_| characters.next().is_none())
}
