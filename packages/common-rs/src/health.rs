//! Port of `check-supabase-health.ts`.

use crate::database::Database;
use crate::heartbeat::Status;

/// Reads one row, because a process can be alive without a route to the database. Meant for
/// `heartbeat::start`.
pub async fn database(_database: &Database) -> Status {
    todo!()
}
