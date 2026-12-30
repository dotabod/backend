//! JSON as `jsonify` of Flask writes it: sorted keys, ASCII only and Python's numbers.

use std::fmt::Write;

use jiff::civil::DateTime;
use serde_json::{Number, Value};

/// Whether Python takes the value as true.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `datetime.isoformat()`, which has no fraction on a whole second.
pub fn isoformat(time: DateTime) -> String {
    if time.subsec_nanosecond() == 0 {
        time.strftime("%Y-%m-%dT%H:%M:%S").to_string()
    } else {
        time.strftime("%Y-%m-%dT%H:%M:%S.%6f").to_string()
    }
}

/// How `jsonify` writes a `datetime`, which it takes to be UTC.
pub fn http_date(time: DateTime) -> String {
    time.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// The body of a reply, without the newline that Flask adds.
pub fn dumps(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value);
    out
}

fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        Value::Number(number) => write_number(out, number),
        Value::String(text) => write_text(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_unstable_by_key(|(key, _)| *key);
            out.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_text(out, key);
                out.push(':');
                write_value(out, item);
            }
            out.push('}');
        }
    }
}

fn write_text(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(character),
            _ => {
                let mut units = [0; 2];
                for unit in character.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

fn write_number(out: &mut String, number: &Number) {
    match number.as_f64() {
        Some(float) if number.is_f64() => out.push_str(&float_repr(float)),
        _ => {
            let _ = write!(out, "{number}");
        }
    }
}

/// `repr` of a Python float: the shortest digits, with an exponent only for very small and
/// very large values.
pub fn float_repr(value: f64) -> String {
    let scientific = format!("{value:e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return scientific;
    };
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if !(-4..16).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exponent.abs());
    }
    let mut text = format!("{value}");
    if !text.contains('.') {
        text.push_str(".0");
    }
    text
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn writes_what_flask_writes() {
        let value = json!({
            "b": 1,
            "a": "é\u{2028}<>&\u{7f}\u{1}\"\\/",
            "f": 0.1 + 0.2,
            "g": 1e16,
            "h": 1e-7,
            "i": 100.0,
            "j": -0.0,
            "k": [null, true, "😀"],
        });
        assert_eq!(
            dumps(&value),
            concat!(
                r#"{"a":"\u00e9\u2028<>&\u007f\u0001\"\\/","b":1,"f":0.30000000000000004,"#,
                r#""g":1e+16,"h":1e-07,"i":100.0,"j":-0.0,"k":[null,true,"\ud83d\ude00"]}"#
            )
        );
    }
}
