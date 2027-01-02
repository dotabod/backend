//! Decides which text may be shown. Port of `packages/profanity-filter`.
//!
//! `data/profanity.txt` holds the words of that package and of the libraries it uses. A Vitest
//! test there keeps the file in step, and checks the same example texts as the test here.

use std::env;
use std::sync::LazyLock;
use std::time::Duration;

use dotabod_common::log;
use regex_lite::Regex;
use reqwest::Client;
use serde_json::{json, Value};

use self::forms::{
    add, ends_line, fold, fold_character, ignore_case, is_word, normalize, without_repeats,
    without_separators, Characters, Forms,
};
use crate::commands::parse::is_space;
use crate::commands::song;
use crate::words::{section, Lines};

mod forms;
mod obscenity;

const DATA: &str = include_str!("../../data/profanity.txt");

/// What flagged text is replaced with.
pub const REDACTED: &str = "***";
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    /// Blank, very short or known to be harmless, so nobody else is asked.
    Safe,
    Flagged,
    /// Passed all word lists. OpenAI decides if there is a key.
    Unknown,
}

pub struct Moderator {
    http: Client,
    url: String,
    key: String,
}

impl Moderator {
    /// An empty `key` leaves the decision to the word lists.
    pub fn new(http: Client, url: &str, key: &str) -> Self {
        Self { http, url: url.trim_end_matches('/').to_owned(), key: key.to_owned() }
    }

    /// Reads `OPENAI_API_KEY` and `OPENAI_URL`.
    pub fn from_env(http: Client) -> Self {
        let read = |name| env::var(name).ok().filter(|value: &String| !value.is_empty());
        let url = read("OPENAI_URL");
        let url = url.as_deref().unwrap_or("https://api.openai.com/v1");
        Self::new(http, url, &read("OPENAI_API_KEY").unwrap_or_default())
    }

    /// Returns the text itself, or `REDACTED`. Only blank text gives a blank result.
    pub async fn moderate(&self, text: &str) -> String {
        let flagged = match check(text) {
            Verdict::Safe => false,
            Verdict::Flagged => true,
            Verdict::Unknown if self.key.is_empty() => false,
            Verdict::Unknown => self.ask(text).await.unwrap_or_else(|error| {
                let error = error.without_url().to_string();
                // Node only prints this one, so it is not reported either.
                log::warn("Error using OpenAI moderation API", json!({ "error": error }));
                false
            }),
        };
        if flagged { REDACTED } else { text }.to_owned()
    }

    async fn ask(&self, text: &str) -> Result<bool, reqwest::Error> {
        let request = self
            .http
            .post(format!("{}/moderations", self.url))
            .bearer_auth(&self.key)
            .timeout(TIMEOUT)
            .json(&json!({ "input": text, "model": "omni-moderation-latest" }));
        let answer: Value = request.send().await?.error_for_status()?.json().await?;
        Ok(answer["results"][0]["flagged"] == true)
    }
}

impl song::Moderator for Moderator {
    async fn moderate(&self, text: &str) -> Option<String> {
        let text = self.moderate(text).await;
        (!text.is_empty()).then_some(text)
    }
}

struct Lists {
    whole: Lines,
    whole_patterns: Regex,
    original: Lines,
    underscore: Lines,
    short: Lines,
    anywhere: Lines,
    tokens: Lines,
    russian: Lines,
    russian_letters: Characters,
    stripped: &'static str,
    slurs: &'static str,
    safe: &'static str,
    evasion: Regex,
    hateful: Regex,
    age: Vec<Regex>,
    underage: Regex,
}

static LISTS: LazyLock<Lists> = LazyLock::new(|| {
    let lines = |name| Lines::new(DATA, name);
    let regex = |source: &str| Regex::new(source).expect("a valid pattern");
    let any_of = |name| section(DATA, name).replace('\n', "|");
    // The text is folded before it is searched, so the patterns are too.
    let folded = |name| {
        let fold = |c: char| if c.is_ascii() { c.to_string() } else { fold(&c.to_string()) };
        regex(&any_of(name).chars().map(fold).collect::<String>())
    };
    Lists {
        whole: lines("whole"),
        whole_patterns: regex(&format!(r"\b(?:{})\b", any_of("whole-patterns"))),
        original: lines("original"),
        underscore: lines("underscore"),
        short: lines("short"),
        anywhere: lines("anywhere"),
        tokens: lines("tokens"),
        russian: lines("russian"),
        russian_letters: Characters::new("russian-letters"),
        stripped: section(DATA, "stripped"),
        slurs: section(DATA, "slurs"),
        safe: section(DATA, "safe"),
        evasion: folded("evasion"),
        hateful: folded("hateful"),
        age: section(DATA, "age").lines().map(regex).collect(),
        underage: regex(section(DATA, "underage")),
    }
});

/// What the word lists say about a text.
pub fn check(text: &str) -> Verdict {
    let lower = text.to_lowercase();
    if text.trim_matches(is_space).is_empty()
        || text.encode_utf16().count() <= 2
        || is_known_safe(&lower)
    {
        return Verdict::Safe;
    }
    let forms = Forms::new(text, lower);
    let is_flagged = has_listed_word(&forms)
        || has_russian(&forms)
        || is_evasive(&forms)
        || is_about_age_or_gender(&forms);
    if is_flagged {
        Verdict::Flagged
    } else {
        Verdict::Unknown
    }
}

fn is_known_safe(lower: &str) -> bool {
    let is_safe = |word: &str| LISTS.safe.lines().any(|safe| safe == word);
    let is_mark = |c| ".,?!;:'\"()[]{}".contains(c);
    LISTS.safe.lines().any(|safe| lower.contains(safe))
        || lower == "fakejoker"
        || lower.split(is_space).all(|word| {
            let word = word.replace(is_mark, "");
            word.is_empty() || is_safe(&word)
        })
}

fn has_listed_word(forms: &Forms) -> bool {
    let lists = &*LISTS;
    has_token(&forms.lower)
        || contains_any(lists.anywhere, &forms.lower)
        || has_whole(lists.original, &ignore_case(&forms.text), is_boundary)
        || has_whole(lists.short, &fold(&forms.text), is_boundary)
        || forms.common.iter().any(|form| {
            let any_case = ignore_case(form);
            // This library compares in lower case, which differs for a few characters.
            let lowered = ignore_case(&form.to_lowercase());
            has_whole(lists.whole, &any_case, is_boundary)
                || lists.whole_patterns.is_match(&any_case)
                || has_whole(lists.underscore, &lowered, |text, at| {
                    let touches = |at: usize| text.as_bytes().get(at) == Some(&b'_');
                    is_boundary(text, at) || touches(at) || at.checked_sub(1).is_some_and(touches)
                })
                || obscenity::is_obscene(form)
        })
}

/// Whether a part between spaces is a listed word, with or without its punctuation.
fn has_token(lower: &str) -> bool {
    let tokens = LISTS.tokens;
    lower
        .split(|c| is_space(c) || c == '+')
        .any(|token| tokens.contains(token) || tokens.contains(&token.replace(|c| !is_word(c), "")))
}

fn contains_any(list: Lines, text: &str) -> bool {
    text.char_indices().any(|(at, _)| list.prefixes(&text[at..]).next().is_some())
}

/// Whether `text` has a listed word that starts and ends where `ends` allows it.
fn has_whole(list: Lines, text: &str, ends: impl Fn(&str, usize) -> bool) -> bool {
    text.char_indices().any(|(at, _)| {
        ends(text, at) && list.prefixes(&text[at..]).any(|length| ends(text, at + length))
    })
}

fn is_boundary(text: &str, at: usize) -> bool {
    let is_word_at = |at: usize| text.as_bytes().get(at).is_some_and(|b| is_word(char::from(*b)));
    at.checked_sub(1).is_some_and(is_word_at) != is_word_at(at)
}

fn has_russian(forms: &Forms) -> bool {
    let normalized = without_separators(&forms.text);
    let normalized = normalized.chars().map(|character| match character {
        '0' => 'о',
        '3' => 'з',
        '4' => 'ч',
        '6' => 'б',
        'y' => 'у',
        other => other,
    });
    let mut texts: Vec<_> = Vec::new();
    for form in &forms.common {
        add(&mut texts, form.to_lowercase());
    }
    add(&mut texts, normalized.collect::<String>().to_lowercase());
    add(&mut texts, forms.joined.clone());
    add(&mut texts, forms.prepared.to_lowercase());
    add(&mut texts, forms.stripped.to_lowercase());
    add(&mut texts, forms.unrepeated.clone());
    add(&mut texts, forms.lower.chars().map(to_cyrillic).collect());
    add(&mut texts, forms.lower.chars().map(to_latin).collect());
    texts.iter().any(|text| contains_any(LISTS.russian, text) || has_disguised_russian(text))
}

/// Whether there is a Russian word with some letters replaced. A letter that is there more than
/// once has to be replaced by the same character everywhere.
fn has_disguised_russian(text: &str) -> bool {
    let letters = &LISTS.russian_letters;
    let original: Vec<_> = text.chars().collect();
    let plain: String = original.iter().map(|c| letters.or_same(*c)).collect();
    plain.char_indices().enumerate().any(|(index, (at, _))| {
        LISTS.russian.prefixes(&plain[at..]).any(|length| {
            let word: Vec<_> = plain[at..at + length].chars().zip(&original[index..]).collect();
            word.iter().all(|(letter, used)| {
                word.iter().all(|(other, instead)| other != letter || instead == used)
            })
        })
    })
}

/// Swaps Latin letters for the Cyrillic ones that look like them.
fn to_cyrillic(character: char) -> char {
    match character {
        'a' => 'а',
        'b' => 'в',
        'c' => 'с',
        'd' => 'д',
        'e' => 'е',
        'h' => 'н',
        'i' => 'и',
        'k' => 'к',
        'm' => 'м',
        'o' => 'о',
        'p' | 'r' => 'р',
        't' => 'т',
        'x' => 'х',
        'y' => 'у',
        other => other,
    }
}

fn to_latin(character: char) -> char {
    let is_cyrillic = matches!(character, 'а'..='я');
    let latin = "abcdehikmoptxy".chars().find(|latin| to_cyrillic(*latin) == character);
    latin.filter(|_| is_cyrillic).unwrap_or(character)
}

fn is_evasive(forms: &Forms) -> bool {
    let is_listed = |word: &str| forms.stripped.to_ascii_lowercase().contains(word);
    if forms.stripped.chars().count() >= 4 && LISTS.stripped.lines().any(is_listed) {
        return true;
    }
    let leet = |character| match character {
        'a' => '4',
        'b' => '8',
        'e' => '3',
        'i' | 'l' => '1',
        'o' => '0',
        's' => '5',
        't' => '7',
        'z' => '2',
        other => other,
    };
    let spaced = one_space(&forms.lower);
    let mut texts = Vec::new();
    for form in [
        &forms.text,
        &forms.lower,
        &forms.prepared,
        &forms.normalized,
        &forms.stripped,
        &forms.unrepeated,
        &forms.joined,
        &spaced.replace(' ', ""),
        &forms.lower.chars().map(leet).collect(),
        &normalize(&without_separators(&forms.unrepeated)),
    ] {
        add(&mut texts, fold(form));
    }
    // One word at a time, because a text may mix tricks.
    let words: Vec<_> = spaced.split(' ').collect();
    if words.len() > 1 {
        for (index, word) in words.iter().enumerate() {
            for changed in [without_separators(word), without_repeats(word, 3)] {
                let mut words = words.clone();
                words[index] = &changed;
                add(&mut texts, fold(&words.join(" ")));
            }
        }
    }
    texts.iter().any(|text| LISTS.evasion.is_match(text))
}

/// Every run of white space as a single space.
fn one_space(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        if !is_space(character) {
            output.push(character);
        } else if !output.ends_with(' ') {
            output.push(' ');
        }
    }
    output
}

fn is_about_age_or_gender(forms: &Forms) -> bool {
    let mut texts = vec![one_space(&forms.lower).trim_matches(' ').to_owned()];
    add(&mut texts, forms.normalized.clone());
    add(&mut texts, forms.prepared.clone());
    add(&mut texts, forms.stripped.to_ascii_lowercase().trim_matches(is_space).to_owned());
    add(&mut texts, forms.unrepeated.clone());
    add(&mut texts, forms.joined.clone());
    let is_hateful = |text: &String| {
        LISTS.slurs.lines().any(|slur| text.contains(slur)) || LISTS.hateful.is_match(&fold(text))
    };
    texts.iter().any(is_hateful)
        || texts.iter().any(|text| is_underage(text))
        || is_underage(&with_digits(&forms.lower))
}

/// Writes numbers up to twelve as digits.
fn with_digits(lower: &str) -> String {
    let mut output = String::with_capacity(lower.len());
    let mut rest = lower;
    while let Some(first) = rest.chars().next() {
        let is_part = |c: char| is_word(fold_character(c));
        let end = rest.find(|c| is_part(c) != is_part(first)).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        output.push_str(match &*fold(word) {
            "one" => "1",
            "two" => "2",
            "three" => "3",
            "four" => "4",
            "five" => "5",
            "six" => "6",
            "seven" => "7",
            "eight" => "8",
            "nine" => "9",
            "ten" => "10",
            "eleven" => "11",
            "twelve" => "12",
            _ => word,
        });
        rest = after;
    }
    output
}

fn is_underage(text: &str) -> bool {
    let compact = text.replace(is_space, "");
    let is_too_young = |pattern: &Regex| {
        let found = pattern.captures(&compact);
        let age = found.and_then(|found| found.name("age")?.as_str().parse::<f64>().ok());
        age.is_some_and(|age| age > 0.0 && age < 13.0)
    };
    LISTS.underage.is_match(&text.replace(ends_line, "\n"))
        || compact.contains("underage")
        // Without a digit there is no age.
        || compact.contains(|c: char| c.is_ascii_digit()) && LISTS.age.iter().any(is_too_young)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_api::FakeApi;

    /// A Vitest test checks the same cases against Node.
    #[test]
    fn gives_the_verdicts_of_node() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../data/profanity_cases.json")).unwrap();
        for case in cases {
            let text = case["text"].as_str().unwrap();
            let verdict = match check(text) {
                Verdict::Safe => "safe",
                Verdict::Flagged => "flagged",
                Verdict::Unknown => "unknown",
            };
            assert_eq!(verdict, case["verdict"], "{text:?}");
        }
    }

    #[tokio::test]
    async fn asks_openai_about_what_the_lists_do_not_know() {
        let flagged = |flagged| (200, json!({ "results": [{ "flagged": flagged }] }));
        let api = FakeApi::start([flagged(true), flagged(false), (500, json!({}))]).await;
        let moderator = Moderator::new(Client::new(), &api.url, "key");
        assert_eq!(moderator.moderate("we need wards").await, REDACTED);
        assert_eq!(moderator.moderate("we need wards").await, "we need wards");
        // A failed request does not hide the text.
        assert_eq!(moderator.moderate("we need wards").await, "we need wards");
        assert_eq!(moderator.moderate("i am 12").await, REDACTED);
        assert_eq!(moderator.moderate("gg").await, "gg");

        let requests = api.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].path, "/moderations");
        assert_eq!(requests[0].headers["authorization"], "Bearer key");
        let body: Value = serde_json::from_str(&requests[0].body).unwrap();
        assert_eq!(body, json!({ "input": "we need wards", "model": "omni-moderation-latest" }));
    }

    #[tokio::test]
    async fn decides_alone_without_a_key() {
        let api = FakeApi::start([]).await;
        let moderator = Moderator::new(Client::new(), &api.url, "");
        assert_eq!(moderator.moderate("we need wards").await, "we need wards");
        assert_eq!(api.requests().len(), 0);
    }
}
