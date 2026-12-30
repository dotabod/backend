//! Reads request parameters and addresses the way Werkzeug and `urllib.parse` do.

use std::fmt::Write;
use std::sync::LazyLock;

use percent_encoding::percent_decode_str;
use regex::Regex;

/// The query of a request. The first value of a name counts.
pub struct Query(Vec<(String, String)>);

/// Decodes one name or value. Bytes that are no UTF-8 stay written as `%XX`.
fn unquote(part: &str) -> String {
    let bytes: Vec<u8> = percent_decode_str(&part.replace('+', " ")).collect();
    let mut out = String::new();
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        for byte in chunk.invalid() {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

impl Query {
    pub fn parse(query: &str) -> Self {
        let pairs = query.split('&').filter(|pair| !pair.is_empty()).map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (unquote(name), unquote(value))
        });
        Self(pairs.collect())
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    /// `parse_bool_param`
    pub fn flag(&self, name: &str, default: bool) -> bool {
        let Some(value) = self.get(name) else { return default };
        match value.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "y" | "on" => true,
            "0" | "false" | "no" | "n" | "off" => false,
            _ => default,
        }
    }
}

/// `str(int(text))` for ASCII digits, of which there can be any number.
pub fn python_int(text: &str) -> Option<String> {
    let text = text.trim();
    let (negative, text) = match text.strip_prefix(['+', '-']) {
        Some(rest) => (text.starts_with('-'), rest),
        None => (false, text),
    };
    // An underscore may only stand between two digits.
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !text.split('_').all(digits) {
        return None;
    }
    let joined = text.replace('_', "");
    let significant = joined.trim_start_matches('0');
    Some(match significant {
        "" => "0".to_owned(),
        _ if negative => format!("-{significant}"),
        _ => significant.to_owned(),
    })
}

/// What `urlparse` finds in an address.
#[derive(Debug, PartialEq)]
pub struct Address {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
}

/// The error is the message of the `ValueError` that Python raises.
pub fn urlparse(url: &str) -> Result<Address, &'static str> {
    let url = url.trim_start_matches(|character| character <= ' ').replace(['\t', '\r', '\n'], "");
    let mut scheme = String::new();
    let mut rest = url.as_str();
    if let Some((before, after)) = url.split_once(':') {
        let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte);
        if before.starts_with(|first: char| first.is_ascii_alphabetic())
            && before.bytes().all(allowed)
        {
            scheme = before.to_ascii_lowercase();
            rest = after;
        }
    }
    let mut netloc = "";
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        (netloc, rest) = after.split_at(end);
        if netloc.contains('[') != netloc.contains(']') {
            return Err("Invalid IPv6 URL");
        }
    }
    let mut path = rest.split(['?', '#']).next().unwrap_or_default();
    // The parameters of the last segment are not part of the path.
    let last = path.rfind('/').map_or(0, |slash| slash + 1);
    if let Some(semicolon) = path[last..].find(';') {
        path = &path[..last + semicolon];
    }
    Ok(Address { scheme, netloc: netloc.to_owned(), path: path.to_owned() })
}

static CLIP_PATTERNS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        r"clips\.twitch\.tv/([a-zA-Z0-9]+)",
        r"twitch\.tv/\w+/clip/([a-zA-Z0-9-]+)",
        r"clip=([a-zA-Z0-9-]+)",
    ]
    .map(|pattern| Regex::new(pattern).expect("a valid pattern"))
});

/// `extract_clip_id` of `api_server.py`.
pub fn extract_clip_id(url: &str) -> Result<Option<String>, &'static str> {
    let found = CLIP_PATTERNS.iter().find_map(|pattern| pattern.captures(url));
    if let Some(found) = found {
        return Ok(Some(found[1].to_owned()));
    }
    let path = urlparse(url)?.path;
    Ok(path.split('/').rfind(|part| !part.is_empty()).map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_query_as_werkzeug_does() {
        let query = Query::parse("a=1+2%20%zz%ff&&d&a=2&f=%20YeS%20&g=2");
        assert_eq!(query.get("a"), Some("1 2 %zz%FF"));
        assert_eq!(query.get("d"), Some(""));
        assert_eq!(query.get("e"), None);
        assert!(query.flag("f", false));
        assert!(query.flag("g", true));
        assert!(!query.flag("g", false));
    }

    #[test]
    fn reads_integers_as_python_does() {
        for (text, number) in [
            (" 12 ", Some("12")),
            ("+12", Some("12")),
            ("-0", Some("0")),
            ("-007", Some("-7")),
            ("1_000", Some("1000")),
            ("123456789012345678901234567890", Some("123456789012345678901234567890")),
            ("1__0", None),
            ("_1", None),
            ("1_", None),
            ("0x10", None),
            ("1.0", None),
            ("", None),
            ("-", None),
        ] {
            assert_eq!(python_int(text).as_deref(), number, "{text:?}");
        }
    }

    #[test]
    fn finds_the_clip_in_an_address() {
        for (url, id) in [
            ("https://clips.twitch.tv/Abc-def", Some("Abc")),
            ("https://www.twitch.tv/some_one/clip/Abc-def?x=1", Some("Abc-def")),
            ("https://clips.twitch.tv/embed?clip=Abc-def&p=y", Some("embed")),
            ("https://x.test/?clip=Abc-def", Some("Abc-def")),
            ("https://x.test/a/b;c/d;e/?q=1", Some("d;e")),
            ("https://x.test/a/b;c?q=1", Some("b")),
            ("https://x.test/", None),
            ("plain", Some("plain")),
        ] {
            assert_eq!(extract_clip_id(url), Ok(id.map(str::to_owned)), "{url}");
        }
        assert_eq!(urlparse("//[x/"), Err("Invalid IPv6 URL"));
        let address = urlparse(" HTTPS://User@Host:1/p#f").unwrap();
        assert_eq!((address.scheme.as_str(), address.netloc.as_str()), ("https", "User@Host:1"));
        assert_eq!(urlparse("clips.twitch.tv/x").unwrap().netloc, "");
    }
}
