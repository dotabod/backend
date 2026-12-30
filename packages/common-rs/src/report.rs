//! Sends errors to Sentry when `SENTRY_DSN` is set. Port of `error-reporter.ts`.
//!
//! `log::error` reports by itself. Only fields known to be safe leave the host, and all text is
//! scrubbed, because user IDs double as overlay and GSI tokens.

/// Call this first in `main`. From then on a panic anywhere, also in a task, is reported and ends
/// the process with code 1, as an uncaught error does in Node.
pub fn start() {
    todo!()
}

/// Exits once the errors logged so far have been sent, or after two seconds.
pub fn exit_after_reporting(_code: i32) -> ! {
    todo!()
}
