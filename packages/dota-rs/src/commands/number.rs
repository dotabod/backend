//! Numbers as JavaScript reads and prints them.

use serde_json::{json, Value};

use super::parse::is_space;

/// Reads text like `Number(text)`. `None` stands for `NaN`.
pub fn parse_number(text: &str) -> Option<f64> {
    let text = text.trim_matches(is_space);
    if text.is_empty() {
        return Some(0.0);
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = text.to_ascii_lowercase().strip_prefix(prefix) {
            let digits = Some(digits).filter(|digits| !digits.starts_with('+'))?;
            return u64::from_str_radix(digits, radix).ok().map(|number| number as f64);
        }
    }
    match text {
        "Infinity" | "+Infinity" => Some(f64::INFINITY),
        "-Infinity" => Some(f64::NEG_INFINITY),
        // Rust also reads words such as "nan".
        _ if text.contains(|c: char| c.is_ascii_alphabetic() && !matches!(c, 'e' | 'E')) => None,
        _ => text.parse().ok(),
    }
}

/// A number for JSON, where JavaScript writes 5000 and not 5000.0.
pub fn whole(number: f64) -> Value {
    if number.fract() == 0.0 {
        json!(number as i64)
    } else {
        json!(number)
    }
}

/// Adds thousands separators, as `toLocaleString()` does in English.
pub fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut output = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            output.push(',');
        }
        output.push(digit);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Vitest test checks the same cases against JavaScript.
    #[test]
    fn matches_javascript() {
        let cases: Value = serde_json::from_str(include_str!("../../data/numbers.json")).unwrap();
        for case in cases["parsed"].as_array().unwrap() {
            let text = case["text"].as_str().unwrap();
            assert_eq!(parse_number(text), case["number"].as_f64(), "{text:?}");
        }
        for case in cases["thousands"].as_array().unwrap() {
            assert_eq!(thousands(case["number"].as_u64().unwrap()), case["text"].as_str().unwrap());
        }
    }
}
