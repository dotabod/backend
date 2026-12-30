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

/// How many packets of a Socket.IO server can wait for one client. The library drops the rest
/// without a word. Its own limit of 128 is too low, because requests that end at the same time are
/// answered at the same time. This one lasts until the ping of a client that hangs times out. Only
/// packets that really wait take memory.
pub const MAX_WAITING: usize = 65_536;

/// A JSON object that keeps the order of its keys.
pub type Object = serde_json::Map<String, serde_json::Value>;
