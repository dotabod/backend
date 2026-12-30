//! Splits a chat message into a command and its arguments.

/// Chat clients add this invisible character to send the same message twice.
const DUPLICATE_MARK: char = '\u{E0000}';

#[derive(Debug, PartialEq)]
pub struct Parsed {
    /// Lowercase, without the `!`. May end in `=`, as in `!mmr=`.
    pub command: String,
    pub args: Vec<String>,
}

pub fn parse(text: &str) -> Option<Parsed> {
    let text = text.replace(DUPLICATE_MARK, "");
    let text = text.strip_prefix('!')?;
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let word = text.find(|c| !is_word(c)).unwrap_or(text.len());
    if word == 0 {
        return None;
    }
    let end = if text[word..].starts_with('=') { word + 1 } else { word };
    let rest = text[end..].trim_start_matches(is_space);
    let line = rest.split(['\n', '\r', '\u{2028}', '\u{2029}']).next().unwrap_or_default();
    let args = line.split(is_space).filter(|arg| !arg.is_empty()).map(unquote).collect();
    Some(Parsed { command: text[..end].to_ascii_lowercase(), args })
}

/// Node splits on spaces before it looks at quotes, so an argument that starts with a quote
/// loses its last character, whatever that is.
fn unquote(arg: &str) -> String {
    let Some(quoted) = arg.strip_prefix('"') else {
        return arg.to_owned();
    };
    let mut characters = quoted.chars();
    characters.next_back();
    characters.as_str().to_owned()
}

/// What JavaScript counts as white space.
pub fn is_space(c: char) -> bool {
    c == '\u{FEFF}' || (c.is_whitespace() && c != '\u{85}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// A Vitest test checks the same cases against Node.
    #[test]
    fn parses_like_node() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../data/command_parsing.json")).unwrap();
        for case in cases {
            let text = case["text"].as_str().unwrap();
            let words = parse(text).map_or_else(Vec::new, |parsed| {
                std::iter::once(parsed.command).chain(parsed.args).collect()
            });
            assert_eq!(Value::from(words), case["words"], "{text:?}");
        }
    }
}
