//! Port of `check-supabase-health.ts`.

use std::time::Duration;

use tokio::time::timeout;

use crate::database::Database;
use crate::heartbeat::Status;

const TIMEOUT: Duration = Duration::from_secs(8);

/// Reads one row, because a process can be alive without a route to the database. Meant for
/// `heartbeat::start`.
pub async fn database(database: &Database) -> Status {
    let query = [("select", "id"), ("limit", "1")];
    let problem = match timeout(TIMEOUT, database.select("users", &query)).await {
        Ok(Ok(_)) => return Status { up: true, message: "supabase reachable".to_owned() },
        Ok(Err(error)) if error.code.is_some() => format!("supabase error: {error}"),
        Ok(Err(error)) => format!("supabase unreachable: {error}"),
        Err(_) => "supabase unreachable: timed out".to_owned(),
    };
    Status { up: false, message: problem }
}
