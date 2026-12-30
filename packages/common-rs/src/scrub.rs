//! Makes free text safe to send elsewhere. Port of `scrubText` in `error-reporter.ts`.

use std::sync::LazyLock;

use regex_lite::{Captures, Regex};

const MAX_INPUT: usize = 4000;
const MAX_OUTPUT: usize = 500;

static RULES: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
    [
        (r"(?i)\b(Bearer|OAuth)\s+\S+", "$1 <redacted>"),
        (r"(\w+://)[^\s/@]+@", "$1<redacted>@"),
        (r"(https?://[^\s?#]+)[?#]\S*", "$1"),
        (r#"(?i)[^\s@"'<>]+@[^\s@"'<>]+\.[a-z]{2,}"#, "<email>"),
    ]
    .map(|(pattern, replacement)| (regex(pattern), replacement))
});
static LONG_WORD: LazyLock<Regex> = LazyLock::new(|| regex(r"[\w-]{20,}"));
static LONG_NUMBER: LazyLock<Regex> = LazyLock::new(|| regex(r"[0-9]{6,}"));

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the patterns are valid")
}

/// Removes tokens, account IDs, emails and query strings.
pub(crate) fn text(text: &str) -> String {
    let mut text = match text.char_indices().nth(MAX_INPUT) {
        // Cut at a space, so half a token never slips past the length check below.
        Some((end, _)) => text[..end].trim_end_matches(|c: char| !c.is_whitespace()).to_owned(),
        None => text.to_owned(),
    };
    for (pattern, replacement) in &*RULES {
        text = pattern.replace_all(&text, *replacement).into_owned();
    }
    let hide_ids = |word: &Captures<'_>| {
        let word = &word[0];
        if word.contains(|c: char| c.is_ascii_digit()) { "<id>" } else { word }.to_owned()
    };
    text = LONG_WORD.replace_all(&text, hide_ids).into_owned();
    LONG_NUMBER.replace_all(&text, "<id>").chars().take(MAX_OUTPUT).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_node() {
        let cases: Vec<(String, String)> =
            serde_json::from_str(include_str!("../data/scrub.json")).unwrap();
        for (input, expected) in cases {
            assert_eq!(text(&input), expected, "{input}");
        }
    }

    #[test]
    fn never_leaves_half_a_token() {
        let long = format!("{} cm3x9k2p10000abcd1234efgh", "a ".repeat(1990));
        assert!(!text(&long).contains("cm3x"));
        assert_eq!(text(&"a ".repeat(3000)).len(), MAX_OUTPUT);
    }
}
