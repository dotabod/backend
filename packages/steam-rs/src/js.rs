//! Values as the Node service sees them. Both versions share the database, and dota reads the
//! replies of both.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use dotabod_common::time;
use jiff::Timestamp;
use mongodb::bson::{serialize_to_bson, Array, Bson, DateTime, Document};
use serde::{Serialize, Serializer};
use serde_json::Value;

/// Above this, JavaScript cannot tell neighboring whole numbers apart.
const LARGEST_WHOLE: f64 = 9_007_199_254_740_992.0;

/// JavaScript has one kind of number. Its driver saves the whole ones as 32-bit integers if they
/// fit, and everything else as doubles.
pub fn number(value: f64) -> Bson {
    let whole = value as i32;
    let is_negative_zero = value == 0.0 && value.is_sign_negative();
    if f64::from(whole) == value && !is_negative_zero {
        Bson::Int32(whole)
    } else {
        Bson::Double(value)
    }
}

pub fn as_number(value: &Bson) -> Option<f64> {
    match value {
        Bson::Int32(value) => Some(f64::from(*value)),
        Bson::Int64(value) => Some(*value as f64),
        Bson::Double(value) => Some(*value),
        _ => None,
    }
}

/// Whether `if (value)` holds in JavaScript.
pub fn is_truthy(value: Option<&Bson>) -> bool {
    match value {
        None | Some(Bson::Null | Bson::Undefined) => false,
        Some(Bson::Boolean(value)) => *value,
        Some(Bson::String(text)) => !text.is_empty(),
        Some(value) => as_number(value).is_none_or(|value| value != 0.0 && !value.is_nan()),
    }
}

pub fn from_json(value: Value) -> Bson {
    match value {
        Value::Null => Bson::Null,
        Value::Bool(value) => Bson::Boolean(value),
        Value::Number(value) => value.as_f64().map_or(Bson::Null, number),
        Value::String(text) => Bson::String(text),
        Value::Array(values) => Bson::Array(values.into_iter().map(from_json).collect()),
        Value::Object(fields) => {
            Bson::Document(fields.into_iter().map(|(key, value)| (key, from_json(value))).collect())
        }
    }
}

/// Turns a message into what the Node service would save.
pub fn document(message: &impl Serialize) -> Document {
    match serialize_to_bson(message).map(with_js_numbers) {
        Ok(Bson::Document(document)) => document,
        // Messages are plain structures, which can always be written.
        _ => Document::new(),
    }
}

fn with_js_numbers(value: Bson) -> Bson {
    match value {
        Bson::Int64(value) => number(value as f64),
        Bson::Array(values) => Bson::Array(values.into_iter().map(with_js_numbers).collect()),
        Bson::Document(fields) => Bson::Document(
            fields.into_iter().map(|(key, value)| (key, with_js_numbers(value))).collect(),
        ),
        other => other,
    }
}

/// Bytes from the database become text, unlike those that just arrived from Steam.
pub fn from_database(value: Bson) -> Bson {
    match value {
        Bson::Binary(binary) => Bson::String(STANDARD.encode(binary.bytes)),
        Bson::Array(values) => Bson::Array(values.into_iter().map(from_database).collect()),
        Bson::Document(fields) => Bson::Document(
            fields.into_iter().map(|(key, value)| (key, from_database(value))).collect(),
        ),
        other => other,
    }
}

/// Writes documents as `JSON.stringify` does.
pub struct Reply<'a>(pub &'a Bson);

/// The same for a whole document.
pub struct DocumentReply<'a>(pub &'a Document);

pub struct ArrayReply<'a>(pub &'a Array);

impl Serialize for DocumentReply<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(key, value)| (key, Reply(value))))
    }
}

impl Serialize for ArrayReply<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(Reply))
    }
}

impl Serialize for Reply<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Bson::Document(fields) => DocumentReply(fields).serialize(serializer),
            Bson::Array(values) => ArrayReply(values).serialize(serializer),
            Bson::String(text) => serializer.serialize_str(text),
            Bson::Boolean(value) => serializer.serialize_bool(*value),
            Bson::Int32(value) => serializer.serialize_i32(*value),
            Bson::Int64(value) => serializer.serialize_i64(*value),
            Bson::Double(value) if value.fract() == 0.0 && value.abs() < LARGEST_WHOLE => {
                serializer.serialize_i64(*value as i64)
            }
            Bson::Double(value) => serializer.serialize_f64(*value),
            Bson::DateTime(at) => serializer.serialize_str(&iso(*at)),
            Bson::ObjectId(id) => serializer.serialize_str(&id.to_hex()),
            // Socket.IO sends these next to the text.
            Bson::Binary(binary) => serializer.serialize_bytes(&binary.bytes),
            _ => serializer.serialize_none(),
        }
    }
}

fn iso(at: DateTime) -> String {
    time::iso(Timestamp::from_millisecond(at.timestamp_millis()).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::spec::BinarySubtype;
    use mongodb::bson::{doc, Binary};
    use serde_json::json;

    /// Checked with the Node driver.
    #[test]
    fn saves_numbers_as_the_node_driver_does() {
        for whole in [1.0, 2_147_483_647.0, -2_147_483_648.0] {
            assert!(matches!(number(whole), Bson::Int32(_)), "{whole}");
        }
        for double in [-0.0, 1.5, 2_147_483_648.0, -2_147_483_649.0, 1e300] {
            assert_eq!(number(double), Bson::Double(double));
        }
        let parsed = from_json(json!({ "x": 1.0, "id": 4_294_967_295_u32, "list": [null, "a"] }));
        let expected = doc! { "x": 1, "id": 4_294_967_295.0, "list": [Bson::Null, "a"] };
        assert_eq!(parsed, Bson::Document(expected));
    }

    #[test]
    fn replies_with_what_json_stringify_writes() {
        let saved = doc! {
            "createdAt": DateTime::from_millis(1_798_623_566_700),
            "id": 4_294_967_295.0,
            "long": 5_i64,
            "part": 0.25,
            "none": Bson::Null,
            "list": [true, { "a": "b" }],
        };
        assert_eq!(
            serde_json::to_string(&DocumentReply(&saved)).unwrap(),
            concat!(
                r#"{"createdAt":"2026-12-30T09:39:26.700Z","id":4294967295,"long":5,"part":0.25,"#,
                r#""none":null,"list":[true,{"a":"b"}]}"#
            )
        );
    }

    #[test]
    fn turns_saved_bytes_into_text() {
        let bytes =
            Bson::Binary(Binary { subtype: BinarySubtype::Generic, bytes: vec![0, 255, 7] });
        let saved = Bson::Document(doc! { "items": [{ "buffer": bytes, "limit": 3 }] });
        let expected = doc! { "items": [{ "buffer": "AP8H", "limit": 3 }] };
        assert_eq!(from_database(saved), Bson::Document(expected));
    }

    #[test]
    fn knows_what_is_truthy() {
        for value in [Bson::Null, 0.into(), 0.0.into(), "".into(), false.into(), f64::NAN.into()] {
            assert!(!is_truthy(Some(&value)), "{value:?}");
        }
        for value in [1.into(), "0".into(), true.into(), Bson::Array(vec![])] {
            assert!(is_truthy(Some(&value)), "{value:?}");
        }
        assert!(!is_truthy(None));
    }
}
