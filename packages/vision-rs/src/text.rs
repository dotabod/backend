//! What is made of the text that Tesseract reads.

use std::sync::LazyLock;

use regex::Regex;

fn pattern(pattern: &str) -> Regex {
    // Only fixed patterns come here.
    Regex::new(pattern).expect("a valid pattern")
}

/// Removes what is not part of a name: everything but letters and numbers of any script,
/// underscores, spaces, dashes and dots.
pub fn clean_name(text: &str) -> String {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| pattern(r"[^\p{L}\p{N}_\s\-.]"));
    OTHER.replace_all(text, "").trim().to_owned()
}

/// Whether a text looks like a player name rather than parts of the interface.
pub fn is_plausible_name(text: &str) -> bool {
    static LETTER: LazyLock<Regex> = LazyLock::new(|| pattern("[A-Za-zА-Яа-я]"));
    text.trim().chars().count() >= 2 && LETTER.is_match(text)
}

/// Faint edges of an empty slot read as short repeated glyphs such as "ee".
pub fn is_noise(text: &str) -> bool {
    let text = text.trim();
    let lower = text.to_lowercase();
    let mut characters = lower.chars();
    let first = characters.next();
    let repeated = first.is_some() && characters.all(|c| Some(c) == first);
    text.chars().count() <= 2 || repeated
}

/// `_parse_top_bar_rank`. The text must have the word "Rank", or the digits could be the
/// leaderboard number on the medal.
pub fn top_bar_rank(text: &str, confidence: f64, min_confidence: f64) -> Option<u32> {
    static ANCHOR: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"(?i)(?:[rр]?\s*[aаoо]\s*[nн]+\s*[kкgг]?|[rр]\s*[aа]\s*[nн])\s*(\d\s\d{3}|\d+)")
    });
    if confidence < min_confidence {
        return None;
    }
    // Four digits are drawn as "2 726", so spaces inside the number are dropped.
    let digits: String = ANCHOR.captures(text)?[1].split_whitespace().collect();
    if digits.len() > 4 {
        return None;
    }
    digits.parse().ok().filter(|rank| (1..=5000).contains(rank))
}

/// The rank and text of `extract_rank_text`. `first` is the read of the adjusted banner. If
/// nothing of it is left, `second` reads the plain one.
pub fn read_banner(first: &str, second: impl FnOnce() -> Option<String>) -> Option<(u32, String)> {
    let kept = |c: &char| "RankАНГ0123456789 ".contains(*c);
    let mut text: String = first.trim().chars().filter(kept).collect();
    if text.is_empty() {
        text = second()?.trim().to_owned();
    }
    banner_rank(&text).map(|rank| (rank, text))
}

/// The number of `extract_rank_text`, from the text of a rank banner.
fn banner_rank(text: &str) -> Option<u32> {
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| pattern("[0-9]+"));
    static GROUPED: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b[0-9]+(?:\s+[0-9]+)+\b"));
    let mut groups = DIGITS.find_iter(text);
    let first = groups.next()?.as_str();
    // Without the word, several numbers are taken as one number with spaces.
    let joined = (!text.contains("Rank") && groups.next().is_some())
        .then(|| GROUPED.find(text))
        .flatten()
        .map(|found| found.as_str().split_whitespace().collect::<String>());
    Some(truncate(joined.as_deref().unwrap_or(first)))
}

/// Drops digits from the end until the number is a possible rank.
fn truncate(digits: &str) -> u32 {
    let digits = digits.trim_start_matches('0');
    let prefix = |len: usize| digits[..len.min(digits.len())].parse().unwrap_or(0);
    let four = prefix(4);
    if four <= 5000 {
        four
    } else {
        prefix(3)
    }
}
