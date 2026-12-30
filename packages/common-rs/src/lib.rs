//! What the Rust services share. The Node services stay authoritative until both behave the
//! same.

pub mod database;
pub mod disable;
pub mod health;
pub mod heartbeat;
pub mod i18n;
pub mod log;
pub mod mongo;
pub mod realtime;
pub mod report;
mod scrub;
pub mod signal;
pub mod socket_client;
pub mod time;
pub mod twitch;

/// A JSON object that keeps the order of its keys.
pub type Object = serde_json::Map<String, serde_json::Value>;
