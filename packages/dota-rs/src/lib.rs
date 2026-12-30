//! Rust port of the `packages/dota` service. The Node service stays authoritative until
//! both produce the same output for the same packets.

pub mod accounts;
pub mod changes;
pub mod database;
pub mod game_events;
pub mod heroes;
pub mod i18n;
pub mod ingress;
pub mod objectives;
pub mod overlay;
pub mod overlay_socket;
pub mod packet;
pub mod realtime;
pub mod reminders;
pub mod roster;
pub mod session;
pub mod settings;
pub mod snapshot;
pub mod socket_client;
pub mod store;
pub mod streamer;
