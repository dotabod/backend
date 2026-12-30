//! What the Node service sent to the same fake, and what its libraries write and read.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::Value;

static NODE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("node-frames.json")).unwrap());

/// By the name of the message, the header and the body of each that differs from the one before.
pub type Frames = BTreeMap<String, Vec<String>>;

pub fn token(name: &str) -> String {
    NODE["tokens"][name].as_str().unwrap().to_owned()
}

pub fn frames(scenario: &str) -> Frames {
    serde_json::from_value(NODE[scenario].clone()).unwrap()
}

pub fn replies() -> Value {
    NODE["replies"].clone()
}

/// The bytes of an answer from the Game Coordinator, and the reply that Node makes of it.
pub fn answer(name: &str) -> (Vec<u8>, Value) {
    let answer = &NODE["answers"][name];
    (from_hex(answer["bytes"].as_str().unwrap()), answer["reply"].clone())
}

pub fn from_hex(text: &str) -> Vec<u8> {
    let digit = |at| u8::from_str_radix(&text[at..at + 2], 16).unwrap();
    (0..text.len()).step_by(2).map(digit).collect()
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
