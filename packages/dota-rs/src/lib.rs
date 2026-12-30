//! Rust port of the `packages/dota` service. The Node service stays authoritative until
//! both produce the same output for the same packets.

pub mod changes;
pub mod ingress;
pub mod packet;
pub mod session;
pub mod settings;
