//! Makes replies fit into one chat message. Twitch counts UTF-16 units, like JavaScript.

use std::borrow::Cow;

const LIMIT: usize = 500;
/// Twitch refuses a repeated message. This invisible ending makes it a different one.
const DISTINCT: &str = " \u{34f}";
const HINT: &str = " · Also try !";

pub fn fit(message: &str) -> Cow<'_, str> {
    fit_within(message, LIMIT)
}

/// The same message, but not to Twitch.
pub fn fit_distinct(message: &str) -> String {
    fit_within(message, LIMIT - units(DISTINCT)).into_owned() + DISTINCT
}

pub fn units(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// What JavaScript calls white space.
pub fn is_space(character: char) -> bool {
    (character.is_whitespace() && character != '\u{85}') || character == '\u{feff}'
}

/// Drops a command hint first. Then shortens the text, but keeps a link at its end.
fn fit_within(message: &str, limit: usize) -> Cow<'_, str> {
    // No text has more units than bytes.
    if message.len() <= limit || units(message) <= limit {
        return message.into();
    }
    let (answer, hint) = message.split_at(message.len() - hint(message).len());
    if units(answer) <= limit {
        return answer.into();
    }
    let link = link(answer);
    let (link_units, hint_units) = (units(link), units(hint));
    let (ending, ending_units) = if link.is_empty() || link_units >= limit {
        (["", ""], 0)
    } else if link_units + hint_units < limit {
        ([link, hint], link_units + hint_units)
    } else {
        ([link, ""], link_units)
    };
    // One unit is for the ellipsis.
    let mut room = limit - ending_units - 1;
    let start = answer.chars().take_while(|character| {
        let fits = character.len_utf16() <= room;
        room = room.saturating_sub(character.len_utf16());
        fits
    });
    start.chain(['…']).chain(ending.into_iter().flat_map(str::chars)).collect::<String>().into()
}

/// The suggestion of another command at the end, such as ` · Also try !hero`.
fn hint(message: &str) -> &str {
    let is_name = |text: &str| {
        !text.is_empty()
            && text.chars().all(|it| it.is_ascii_alphanumeric() || matches!(it, '_' | '-'))
    };
    message
        .rfind(HINT)
        .map(|start| &message[start..])
        .filter(|hint| is_name(&hint[HINT.len()..]))
        .unwrap_or_default()
}

/// The link at the end with the space and sign before it, such as ` · dota2.com/hero/lina`.
fn link(answer: &str) -> &str {
    let Some(space) = answer.rfind(' ').filter(|space| is_link(&answer[space + 1..])) else {
        return "";
    };
    let before = &answer[..space];
    let sign = [" ·", " →"].into_iter().find(|sign| before.ends_with(sign));
    &answer[space - sign.map_or(0, str::len)..]
}

fn is_link(word: &str) -> bool {
    if word.contains(is_space) {
        return false;
    }
    let after = |scheme: &str| {
        let start = word.get(..scheme.len())?;
        start.eq_ignore_ascii_case(scheme).then(|| &word[scheme.len()..])
    };
    if after("https://").or(after("http://")).is_some_and(|address| !address.is_empty()) {
        return true;
    }
    let host = word.split(['/', '?', '#']).next().unwrap_or_default();
    host.rsplit_once('.').is_some_and(|(name, end)| {
        let is_allowed = |it: char| it.is_ascii_alphanumeric() || matches!(it, '_' | '.' | '-');
        !name.is_empty()
            && name.chars().all(is_allowed)
            && end.len() >= 2
            && end.chars().all(|it| it.is_ascii_alphabetic())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    /// `rust-chat-cases.test.ts` checks the same cases against Node.
    #[test]
    fn matches_node() {
        #[derive(Deserialize)]
        struct Cases {
            fit: Vec<Case>,
        }
        /// A part that is a number stands for that many times the letter x.
        #[derive(Deserialize)]
        struct Case {
            name: String,
            message: Vec<String>,
            first: Vec<String>,
            retry: Vec<String>,
        }
        let expand = |parts: Vec<String>| -> String {
            let expand = |part: String| part.parse().map_or(part, |count| "x".repeat(count));
            parts.into_iter().map(expand).collect()
        };
        let cases: Cases = serde_json::from_str(include_str!("../data/cases.json")).unwrap();
        for Case { name, message, first, retry } in cases.fit {
            let message = expand(message);
            assert_eq!(fit(&message), expand(first), "{name}");
            assert_eq!(fit_distinct(&message), expand(retry), "{name}, retried");
        }
    }
}
