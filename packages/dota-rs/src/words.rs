//! Word lists as text with one word on each line. They are searched where they are, so they take
//! no memory besides the program itself.

use std::iter;

/// A list from a data file. Each one starts after a line such as `=== name`.
pub fn section(data: &'static str, name: &str) -> &'static str {
    let (_, rest) = data.split_once(&format!("=== {name}\n")).expect("a list with this name");
    rest.split_once("\n=== ").map_or(rest, |(lines, _)| lines).trim_end_matches('\n')
}

/// Lines in byte order.
#[derive(Clone, Copy)]
pub struct Lines(&'static [u8]);

impl Lines {
    pub fn new(data: &'static str, name: &str) -> Self {
        Self(section(data, name).as_bytes())
    }

    pub fn contains(self, word: &str) -> bool {
        self.prefixes(word).next() == Some(word.len())
    }

    /// The lengths of all lines that `text` starts with, longest first.
    pub fn prefixes(self, text: &str) -> impl Iterator<Item = usize> + '_ {
        let mut text = text.as_bytes();
        iter::from_fn(move || {
            while !text.is_empty() {
                let line = self.last_up_to(text)?;
                let same = line.iter().zip(text).take_while(|(a, b)| a == b).count();
                // Every other line that `text` starts with is also the start of this line.
                if same == line.len() {
                    text = &text[..same - 1];
                    return Some(same);
                }
                text = &text[..same];
            }
            None
        })
    }

    /// The line that starts with `key`, without the key.
    pub fn after(self, key: &str) -> Option<&'static str> {
        // Keys end with a tab, which sorts before everything else in a line.
        let line = self.last_up_to(format!("{key}\u{10FFFF}").as_bytes())?;
        std::str::from_utf8(line).ok()?.strip_prefix(key)
    }

    /// The last line that does not come after `text`.
    fn last_up_to(self, text: &[u8]) -> Option<&'static [u8]> {
        let is_end = |byte: &u8| *byte == b'\n';
        let (mut low, mut high) = (0, self.0.len());
        let mut found = None;
        while low < high {
            let middle = low.midpoint(high);
            let start = self.0[low..middle].iter().rposition(is_end).map_or(low, |at| low + at + 1);
            let end =
                self.0[middle..].iter().position(is_end).map_or(self.0.len(), |at| middle + at);
            let line = &self.0[start..end];
            if line <= text {
                found = Some(line);
                low = end + 1;
            } else {
                high = start;
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = "=== one\na\nab\nabcd\nb\nдa\n=== two\nkey\tvalue\nkeys\tmore\n";

    #[test]
    fn finds_words_and_the_words_a_text_starts_with() {
        let lines = Lines::new(DATA, "one");
        let prefixes = |text| lines.prefixes(text).collect::<Vec<_>>();
        assert_eq!(prefixes("abcde"), [4, 2, 1]);
        assert_eq!(prefixes("abd"), [2, 1]);
        assert_eq!(prefixes("дaa"), [3]);
        assert!(prefixes("c").is_empty());
        assert!(prefixes("").is_empty());
        for word in ["a", "ab", "abcd", "b", "дa"] {
            assert!(lines.contains(word), "{word}");
        }
        for word in ["", "abc", "0", "я", "key"] {
            assert!(!lines.contains(word), "{word}");
        }
    }

    #[test]
    fn looks_up_values() {
        let lines = Lines::new(DATA, "two");
        assert_eq!(lines.after("key\t"), Some("value"));
        assert_eq!(lines.after("keys\t"), Some("more"));
        assert_eq!(lines.after("ke\t"), None);
    }
}
