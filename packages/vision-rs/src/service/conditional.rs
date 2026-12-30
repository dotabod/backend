//! What Flask's `send_file` adds for a file: its entity tag, its name, and the answers to
//! conditional and `Range` requests, as Werkzeug decides them.

use std::ops::Range;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::LazyLock;

use axum::http::header::{HeaderName, IF_MATCH, IF_MODIFIED_SINCE, IF_NONE_MATCH, IF_RANGE, RANGE};
use axum::http::HeaderMap;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use super::json::float_repr;

static ENTITY_TAG: LazyLock<Regex> = LazyLock::new(|| {
    let pattern = r#"^[ \t]*([Ww]/)?(?:"([^"]*)"|([^" \t,]+))[ \t]*(?:,|$)"#;
    Regex::new(pattern).expect("a valid pattern")
});
/// The punctuation that can stand in a header without quotes.
const TOKEN: &str = "!#$%&'*+-.^_`|~";
/// What stays as it is in the encoded form of a name.
const ATTRIBUTE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'!')
    .remove(b'#')
    .remove(b'$')
    .remove(b'&')
    .remove(b'+')
    .remove(b'-')
    .remove(b'.')
    .remove(b'^')
    .remove(b'_')
    .remove(b'`')
    .remove(b'|')
    .remove(b'~');

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Whole,
    /// These bytes of the file.
    Part(Range<u64>),
    NotModified,
    /// Werkzeug sends the whole file with this one, too.
    PreconditionFailed,
    Unsatisfiable,
}

/// The entity tag, without quotes, as Werkzeug builds it from the time, the size and the path.
pub fn entity_tag(path: &Path, metadata: &std::fs::Metadata) -> String {
    let modified = metadata.mtime() as f64 + metadata.mtime_nsec() as f64 * 1e-9;
    let check = adler2::adler32_slice(path.as_os_str().as_encoded_bytes());
    format!("{}-{}-{check}", float_repr(modified), metadata.len())
}

/// `Content-Disposition`
pub fn disposition(name: &str) -> String {
    let token = |name: &str| {
        name.chars().all(|c| c.is_ascii_alphanumeric() || TOKEN.contains(c)) && !name.is_empty()
    };
    let value = |name: &str| {
        if token(name) {
            name.to_owned()
        } else {
            format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
        }
    };
    if name.is_ascii() {
        return format!("inline; filename={}", value(name));
    }
    let simple: String = name.nfkd().filter(char::is_ascii).collect();
    let encoded = utf8_percent_encode(name, ATTRIBUTE);
    format!("inline; filename={}; filename*=UTF-8''{encoded}", value(&simple))
}

/// How to answer for a file of `length` bytes that changed `modified` seconds after 1970.
pub fn outcome(headers: &HeaderMap, tag: &str, modified: i64, length: u64) -> Outcome {
    let file = File { headers, tag, modified };
    // An `If-Range` that no longer matches asks for the whole file.
    let ranged = headers
        .contains_key(RANGE)
        .then(|| !headers.contains_key(IF_RANGE) || file.unmodified(file.header(IF_RANGE)));
    if ranged == Some(true) && length > 0 {
        return match part(file.header(RANGE), length) {
            Some(range) => Outcome::Part(range),
            None => Outcome::Unsatisfiable,
        };
    }
    if !file.unmodified("") {
        Outcome::Whole
    } else if tags(file.header(IF_MATCH)).next().is_some() {
        Outcome::PreconditionFailed
    } else {
        Outcome::NotModified
    }
}

struct File<'a> {
    headers: &'a HeaderMap,
    tag: &'a str,
    modified: i64,
}

impl File<'_> {
    fn header(&self, name: HeaderName) -> &str {
        self.headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default()
    }

    /// `is_resource_modified`, turned around. `if_range` is empty unless a range is asked for.
    fn unmodified(&self, if_range: &str) -> bool {
        let range_date = date(if_range);
        if !if_range.is_empty() && range_date.is_none() {
            return unquoted(if_range).1 == self.tag;
        }
        let since = range_date.or_else(|| date(self.header(IF_MODIFIED_SINCE)));
        let mut unmodified = since.is_some_and(|since| self.modified <= since);
        let none_match = self.header(IF_NONE_MATCH);
        if tags(none_match).next().is_some() {
            unmodified = none_match == "*" || tags(none_match).any(|(_, tag)| tag == self.tag);
        }
        // Werkzeug looks for the tag itself here, so even `*` does not list it.
        let matching = self.header(IF_MATCH);
        if tags(matching).next().is_some() {
            unmodified = !tags(matching).any(|(weak, tag)| !weak && tag == self.tag);
        }
        unmodified
    }
}

fn date(text: &str) -> Option<i64> {
    let time = jiff::fmt::rfc2822::parse(text).ok()?;
    Some(time.timestamp().as_second())
}

/// Whether an entity tag is weak, and the tag without quotes.
fn unquoted(text: &str) -> (bool, &str) {
    let text = text.trim();
    let strong = text.strip_prefix("W/").or_else(|| text.strip_prefix("w/"));
    let tag = strong.unwrap_or(text);
    let inner = tag.strip_prefix('"').and_then(|tag| tag.strip_suffix('"'));
    (strong.is_some(), inner.unwrap_or(tag))
}

/// The entity tags of a header as `parse_etags` finds them, each weak or not. `*` is one.
fn tags(list: &str) -> impl Iterator<Item = (bool, &str)> {
    let mut rest = list;
    std::iter::from_fn(move || {
        while !rest.is_empty() {
            if let Some(found) = ENTITY_TAG.captures(rest) {
                rest = &rest[found[0].len()..];
                let tag = found.get(2).or_else(|| found.get(3)).map_or("", |tag| tag.as_str());
                return Some((found.get(1).is_some(), tag));
            }
            // What is not a tag is skipped up to the next comma.
            rest = rest.split_once(',').map_or("", |(_, after)| after);
        }
        None
    })
}

/// The one range of bytes that the header asks for. Several ranges are not served.
fn part(header: &str, length: u64) -> Option<Range<u64>> {
    let (unit, item) = header.split_once('=')?;
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return None;
    }
    let number = |text: &str| {
        let digits = text.bytes().all(|byte| byte.is_ascii_digit());
        digits.then(|| text.parse::<u64>().ok()).flatten()
    };
    let item = item.trim();
    if let Some(back) = item.strip_prefix('-') {
        let back = number(back)?;
        return (back > 0 && back <= length).then(|| length - back..length);
    }
    let (from, last) = item.split_once('-')?;
    let from = number(from.trim())?;
    let end = match last.trim() {
        "" => length,
        last => {
            let last = number(last).filter(|&last| last >= from)?;
            last.saturating_add(1).min(length)
        }
    };
    (from < length).then_some(from..end)
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    const TAG: &str = "1.5-10-7";
    /// Thu, 31 Dec 2026 00:00:00 GMT
    const MODIFIED: i64 = 1_798_675_200;
    const THEN: &str = "Thu, 31 Dec 2026 00:00:00 GMT";
    const BEFORE: &str = "Wed, 30 Dec 2026 00:00:00 GMT";

    fn asked(headers: &[(HeaderName, &'static str)]) -> Outcome {
        let headers = headers
            .iter()
            .map(|(name, value)| (name.clone(), HeaderValue::from_static(value)))
            .collect();
        outcome(&headers, TAG, MODIFIED, 10)
    }

    #[test]
    fn answers_conditional_requests_as_werkzeug_does() {
        use Outcome::{NotModified, PreconditionFailed, Whole};
        assert_eq!(asked(&[]), Whole);
        assert_eq!(asked(&[(IF_MODIFIED_SINCE, THEN)]), NotModified);
        assert_eq!(asked(&[(IF_MODIFIED_SINCE, BEFORE)]), Whole);
        assert_eq!(asked(&[(IF_MODIFIED_SINCE, "yesterday")]), Whole);
        assert_eq!(asked(&[(IF_NONE_MATCH, "W/\"1.5-10-7\"")]), NotModified);
        assert_eq!(asked(&[(IF_NONE_MATCH, "*")]), NotModified);
        assert_eq!(asked(&[(IF_NONE_MATCH, "\"other\""), (IF_MODIFIED_SINCE, THEN)]), Whole);
        assert_eq!(asked(&[(IF_MATCH, "\"other\"")]), PreconditionFailed);
        assert_eq!(asked(&[(IF_MATCH, "\"1.5-10-7\"")]), Whole);
        assert_eq!(asked(&[(IF_MATCH, "*")]), PreconditionFailed);
        // An unclosed quote makes no tag.
        assert_eq!(asked(&[(IF_MATCH, "\"1.5-10-7")]), Whole);
        assert_eq!(asked(&[(IF_NONE_MATCH, "\"a, 1.5-10-7")]), NotModified);
    }

    #[test]
    fn answers_range_requests_as_werkzeug_does() {
        use Outcome::{Part, Unsatisfiable, Whole};
        assert_eq!(asked(&[(RANGE, "bytes=0-3")]), Part(0..4));
        assert_eq!(asked(&[(RANGE, "Bytes= 4- ")]), Part(4..10));
        assert_eq!(asked(&[(RANGE, "bytes=-3")]), Part(7..10));
        assert_eq!(asked(&[(RANGE, "bytes=8-100")]), Part(8..10));
        for range in ["bytes=10-", "bytes=-11", "bytes=-0", "bytes=3-2", "bytes=0-1,3-4", "x=0-1"] {
            assert_eq!(asked(&[(RANGE, range)]), Unsatisfiable, "{range}");
        }
        assert_eq!(asked(&[(RANGE, "bytes=0-3"), (IF_RANGE, "\"1.5-10-7\"")]), Part(0..4));
        assert_eq!(asked(&[(RANGE, "bytes=0-3"), (IF_RANGE, THEN)]), Part(0..4));
        assert_eq!(asked(&[(RANGE, "bytes=0-3"), (IF_RANGE, "\"old\"")]), Whole);
        assert_eq!(asked(&[(RANGE, "bytes=0-3"), (IF_RANGE, BEFORE)]), Whole);
    }

    #[test]
    fn names_the_file() {
        assert_eq!(disposition("a_1.jpg"), "inline; filename=a_1.jpg");
        assert_eq!(disposition("a b.jpg"), "inline; filename=\"a b.jpg\"");
        assert_eq!(disposition("é.jpg"), "inline; filename=e.jpg; filename*=UTF-8''%C3%A9.jpg");
    }
}
