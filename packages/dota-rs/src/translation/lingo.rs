//! Decides what DeepL is asked, and spells out Dota slang that it misreads. Port of
//! `dota-chat-lingo.ts` and `classifyMessage` in `translate-chat-message.ts`.

use std::sync::LazyLock;

use icu_properties::props::{GeneralCategory, GeneralCategoryGroup, Script};
use icu_properties::CodePointMapData;

use super::language::{detect, Language};
use super::DATA;
use crate::words::{section, Lines};

struct Lists {
    dota: Lines,
    english: Lines,
    /// English words that other languages use too.
    shared: Lines,
    /// Russian typed in Latin letters.
    latin_russian: Lines,
    latin_to_cyrillic: &'static str,
    russian_slang: &'static str,
    chinese_slang: &'static str,
    /// The language and its slang.
    latin_slang: [(&'static str, &'static str); 2],
}

static LISTS: LazyLock<Lists> = LazyLock::new(|| Lists {
    dota: Lines::new(DATA, "dota"),
    english: Lines::new(DATA, "english"),
    shared: Lines::new(DATA, "shared"),
    latin_russian: Lines::new(DATA, "latin-russian"),
    latin_to_cyrillic: section(DATA, "latin-to-cyrillic"),
    russian_slang: section(DATA, "russian-slang"),
    chinese_slang: section(DATA, "chinese-slang"),
    latin_slang: [
        ("es", section(DATA, "spanish-slang")),
        ("pt", section(DATA, "portuguese-slang")),
    ],
});

/// Ukrainian, Belarusian, Serbian, Macedonian and Kazakh letters.
const NOT_RUSSIAN: &str = "іїєґўјљњћђџѓќѕәғқңөұүһ";
const UKRAINIAN: &str = "іїєґ";

/// What to translate. Without a source language DeepL detects it.
#[derive(Debug, PartialEq)]
pub struct Request {
    pub source: Option<&'static str>,
    pub text: String,
}

/// `None` if a message needs no translation into `target`.
pub fn request(message: &str, target: &str) -> Option<Request> {
    match classify(message) {
        Language::Unknown => None,
        Language::English if target.starts_with("en") => None,
        Language::English => Some(Request { source: Some("en"), text: message.to_owned() }),
        Language::Other => expand(message, target),
    }
}

/// Lowercase words without punctuation.
pub fn words(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let words = lower.split(|character| !is_word(character)).filter(|word| !word.is_empty());
    words.map(str::to_owned).collect()
}

fn category(character: char) -> GeneralCategory {
    CodePointMapData::<GeneralCategory>::new().get(character)
}

/// Letters, marks and numbers.
fn is_word(character: char) -> bool {
    let word = GeneralCategoryGroup::Letter
        .union(GeneralCategoryGroup::Mark)
        .union(GeneralCategoryGroup::Number);
    word.contains(category(character))
}

fn has_script(text: &str, scripts: &[Script]) -> bool {
    let data = CodePointMapData::<Script>::new();
    text.chars().any(|character| scripts.contains(&data.get(character)))
}

fn has_letter(text: &str, letters: &str) -> bool {
    text.chars().flat_map(char::to_lowercase).any(|character| letters.contains(character))
}

fn is_laughter(word: &str) -> bool {
    let only = |letters: &str| word.chars().all(|character| letters.contains(character));
    let is_long = word.chars().count() >= 3;
    is_long && only("aehx") && word.contains(['h', 'x'])
        || is_long && only("авпх") && word.contains('х')
        || is_long && only("k")
        || word.strip_prefix(['x', 'х']).is_some_and(|rest| {
            !rest.is_empty() && rest.chars().all(|character| matches!(character, 'd' | 'д'))
        })
}

/// `Unknown` also stands for messages that read the same in every language.
fn classify(message: &str) -> Language {
    let mut words = words(message);
    let is_latin_russian = has_latin_russian(&words);
    let is_number = |word: &str| word.chars().all(|character| character.is_ascii_digit());
    words.retain(|word| !is_laughter(word) && !is_number(word));
    // Demo and cheat commands such as "-gold 1000".
    let is_command = message
        .strip_prefix('-')
        .is_some_and(|rest| rest.starts_with(|first: char| first.is_ascii_alphabetic()));
    let is_everywhere = |word: &String| LISTS.dota.contains(word) || LISTS.shared.contains(word);
    if is_command || words.iter().all(is_everywhere) {
        return Language::Unknown;
    }
    let scripts = CodePointMapData::<Script>::new();
    let is_foreign_letter = |character| {
        GeneralCategoryGroup::Letter.contains(category(character))
            && scripts.get(character) != Script::Latin
    };
    // Letters of another script settle it, even in a one-word message.
    if is_latin_russian || message.chars().any(is_foreign_letter) {
        return Language::Other;
    }
    let known = words.iter().filter(|word| LISTS.english.contains(word)).count();
    if message.is_ascii() && known as f64 / words.len() as f64 > 0.3 {
        return Language::English;
    }
    detect(message)
}

/// DeepL takes short Russian and Chinese messages for Bulgarian, Kyrgyz or Japanese, so name the
/// language when the script or the slang shows it. `None` if the text already is in the target
/// language, because DeepL charges for that too.
fn expand(message: &str, target: &str) -> Option<Request> {
    let is_target = match target {
        "el" => has_script(message, &[Script::Greek]),
        "ja" => has_script(message, &[Script::Hiragana, Script::Katakana]),
        "ko" => has_script(message, &[Script::Hangul]),
        "uk" => has_letter(message, UKRAINIAN),
        _ => false,
    };
    if is_target {
        return None;
    }
    let unless = |language: &'static str, text: String| {
        let request = Request { source: Some(language), text };
        (!target.starts_with(language)).then_some(request)
    };
    let unchanged = Request { source: None, text: message.to_owned() };
    if has_script(message, &[Script::Cyrillic]) {
        if has_letter(message, NOT_RUSSIAN) {
            return Some(unchanged);
        }
        return unless("ru", replace_words(message, LISTS.russian_slang));
    }
    if has_script(message, &[Script::Han]) {
        if has_script(message, &[Script::Hiragana, Script::Katakana]) {
            return Some(unchanged);
        }
        return unless("zh", replace_chinese(message));
    }
    if has_latin_russian(&words(message)) {
        return unless("ru", replace_words(&to_cyrillic(message), LISTS.russian_slang));
    }
    for (language, slang) in LISTS.latin_slang {
        let text = replace_words(message, slang);
        if text != message {
            return unless(language, text);
        }
    }
    Some(unchanged)
}

fn has_latin_russian(words: &[String]) -> bool {
    words.iter().any(|word| LISTS.latin_russian.contains(word))
}

fn look_up(list: &'static str, key: &str) -> Option<&'static str> {
    list.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('\t'))
}

/// Replaces every run of characters for which `belongs` holds.
fn replace_runs(
    text: &str,
    belongs: impl Fn(char) -> bool,
    replace: impl Fn(&str) -> String,
) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(&belongs) {
        let (before, found) = rest.split_at(start);
        let end = found.find(|character| !belongs(character)).unwrap_or(found.len());
        output.push_str(before);
        output.push_str(&replace(&found[..end]));
        rest = &found[end..];
    }
    output + rest
}

fn replace_words(message: &str, slang: &'static str) -> String {
    replace_runs(message, is_word, |word| {
        look_up(slang, &word.to_lowercase()).unwrap_or(word).to_owned()
    })
}

/// Chinese has no spaces. The first term in the list wins, so longer ones come first there.
fn replace_chinese(message: &str) -> String {
    let mut output = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(first) = rest.chars().next() {
        let term = LISTS.chinese_slang.lines().find_map(|line| {
            let (term, meaning) = line.split_once('\t')?;
            Some((rest.strip_prefix(term)?, meaning))
        });
        if let Some((after, meaning)) = term {
            output.push_str(meaning);
            rest = after;
        } else {
            output.push(first);
            rest = &rest[first.len_utf8()..];
        }
    }
    output
}

fn to_cyrillic(message: &str) -> String {
    let is_letter = |character: char| character.is_ascii_lowercase() || character == '\'';
    replace_runs(&message.to_lowercase(), is_letter, |word| {
        if LISTS.dota.contains(word) {
            return word.to_owned();
        }
        let mut output = String::with_capacity(word.len() * 2);
        let mut rest = word;
        while !rest.is_empty() {
            // Up to four letters stand for a single one, as in "shch".
            let (length, letter) = (1..=4)
                .rev()
                .find_map(|length| {
                    Some((length, look_up(LISTS.latin_to_cyrillic, rest.get(..length)?)?))
                })
                .unwrap_or((1, &rest[..1]));
            output.push_str(letter);
            rest = &rest[length..];
        }
        output
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// A Vitest test checks the same cases against Node.
    #[test]
    fn asks_for_the_same_text_as_node() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../data/translation_cases.json")).unwrap();
        for case in cases {
            let message = case["message"].as_str().unwrap();
            let request = request(message, case["target"].as_str().unwrap());
            let (sent, source) =
                request.map_or((None, None), |request| (Some(request.text), request.source));
            let expected = (case["sent"].as_str(), case["source"].as_str());
            assert_eq!((sent.as_deref(), source), expected, "{message:?} into {}", case["target"]);
        }
    }
}
