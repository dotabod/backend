//! What the Rust services share. The Node services stay authoritative until both behave the
//! same.

pub mod database;
pub mod heartbeat;
pub mod i18n;
pub mod log;
pub mod realtime;
pub mod socket_client;
pub mod time;

/// A JSON object that keeps the order of its keys.
pub type Object = serde_json::Map<String, serde_json::Value>;
