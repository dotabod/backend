//! The tables, queries and pool of `postgresql_client.py` and `db_migration.py`.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use jiff::civil::DateTime;
use jiff::{SignedDuration, Zoned};
use openssl::error::ErrorStack;
use openssl::ssl::{SslConnector, SslMethod, SslVerifyMode};
use postgres_openssl::MakeTlsConnector;
use serde_json::{json, Map, Value};
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_postgres::{Client, Config, Row};
use uuid::Uuid;

use super::json::{float_repr, truthy};
use super::log::Logger;

const LOG: Logger = Logger("src.postgresql_client");
const MIGRATION_LOG: Logger = Logger("src.db_migration");
pub const DEFAULT_URL: &str = "postgresql://postgres:postgres@localhost:5439/clip_processor";
const MAX_CONNECTIONS: usize = 10;
/// Calls overlap, so several connections stay open between them.
const MAX_IDLE: usize = 8;
/// Without a limit, a server that accepts but never answers blocks the queue forever.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS clip_results (
    id SERIAL PRIMARY KEY,
    clip_id TEXT UNIQUE NOT NULL,
    clip_url TEXT NOT NULL,
    results JSONB NOT NULL,
    processed_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    processing_time_seconds FLOAT
);
CREATE TABLE IF NOT EXISTS processing_queue (
    id SERIAL PRIMARY KEY,
    request_id TEXT UNIQUE NOT NULL,
    clip_id TEXT,
    clip_url TEXT,
    stream_username TEXT,
    num_frames INTEGER DEFAULT 3,
    debug BOOLEAN DEFAULT FALSE,
    force BOOLEAN DEFAULT FALSE,
    include_image BOOLEAN DEFAULT TRUE,
    request_type TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TIMESTAMP NOT NULL,
    started_at TIMESTAMP,
    completed_at TIMESTAMP,
    position INTEGER,
    estimated_completion_time TIMESTAMP,
    estimated_wait_seconds INTEGER,
    result_id TEXT
);
ALTER TABLE clip_results ADD COLUMN IF NOT EXISTS match_id TEXT;
ALTER TABLE processing_queue ADD COLUMN IF NOT EXISTS match_id TEXT;
ALTER TABLE processing_queue ADD COLUMN IF NOT EXISTS only_draft BOOLEAN DEFAULT FALSE;
ALTER TABLE processing_queue ADD COLUMN IF NOT EXISTS retry_count INTEGER DEFAULT 0;
ALTER TABLE processing_queue ADD COLUMN IF NOT EXISTS not_before TIMESTAMP;
ALTER TABLE processing_queue ADD COLUMN IF NOT EXISTS failure_reason TEXT;
CREATE INDEX IF NOT EXISTS idx_clip_results_clip_id ON clip_results (clip_id);
CREATE INDEX IF NOT EXISTS idx_clip_results_match_id ON clip_results (match_id);
CREATE INDEX IF NOT EXISTS idx_processing_queue_match_id ON processing_queue (match_id);
CREATE INDEX IF NOT EXISTS idx_processing_queue_request_id ON processing_queue (request_id);
CREATE INDEX IF NOT EXISTS idx_processing_queue_status ON processing_queue (status);
CREATE INDEX IF NOT EXISTS idx_processing_queue_position ON processing_queue (position);
CREATE INDEX IF NOT EXISTS idx_processing_queue_not_before ON processing_queue (not_before);
";

const INITIAL_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS request_queue (
    request_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    request_type VARCHAR(50) NOT NULL,
    status VARCHAR(50) NOT NULL DEFAULT 'pending',
    clip_url TEXT,
    clip_id VARCHAR(255),
    stream_username VARCHAR(255),
    num_frames INTEGER,
    debug BOOLEAN DEFAULT FALSE,
    force BOOLEAN DEFAULT FALSE,
    include_image BOOLEAN DEFAULT TRUE,
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP,
    started_at TIMESTAMP WITH TIME ZONE,
    completed_at TIMESTAMP WITH TIME ZONE,
    result_id VARCHAR(255)
);
CREATE TABLE IF NOT EXISTS clip_results (
    clip_id VARCHAR(255) PRIMARY KEY,
    clip_url TEXT NOT NULL,
    results JSONB NOT NULL,
    processing_time_seconds FLOAT,
    processed_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    created_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP
);
";

const ADD_MATCH_ID: &str = "
CREATE TABLE IF NOT EXISTS processing_queue (
    id SERIAL PRIMARY KEY,
    request_id TEXT UNIQUE NOT NULL,
    clip_id TEXT,
    clip_url TEXT,
    stream_username TEXT,
    num_frames INTEGER DEFAULT 3,
    debug BOOLEAN DEFAULT FALSE,
    force BOOLEAN DEFAULT FALSE,
    include_image BOOLEAN DEFAULT TRUE,
    request_type TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TIMESTAMP NOT NULL,
    started_at TIMESTAMP,
    completed_at TIMESTAMP,
    position INTEGER,
    estimated_completion_time TIMESTAMP,
    estimated_wait_seconds INTEGER,
    result_id TEXT
);
ALTER TABLE processing_queue ADD COLUMN IF NOT EXISTS match_id VARCHAR(255);
ALTER TABLE clip_results ADD COLUMN IF NOT EXISTS match_id VARCHAR(255);
CREATE INDEX IF NOT EXISTS idx_clip_results_match_id ON clip_results (match_id);
CREATE INDEX IF NOT EXISTS idx_processing_queue_match_id ON processing_queue (match_id);
";

const MIGRATIONS: [(&str, &str); 2] =
    [("001_initial_schema.sql", INITIAL_SCHEMA), ("002_add_match_id.sql", ADD_MATCH_ID)];

/// The local time without a zone, as `datetime.now()` gives it.
pub fn now() -> DateTime {
    let now = Zoned::now().datetime();
    let microseconds = i64::from(now.subsec_nanosecond() / 1000 * 1000);
    let rest = i64::from(now.subsec_nanosecond()) - microseconds;
    now.checked_sub(SignedDuration::from_nanos(rest)).unwrap_or(now)
}

/// A row of `processing_queue`.
#[derive(Debug, Clone)]
pub struct QueueRow {
    pub request_id: String,
    pub request_type: String,
    pub status: String,
    pub clip_id: Option<String>,
    pub clip_url: Option<String>,
    pub stream_username: Option<String>,
    pub match_id: Option<String>,
    pub result_id: Option<String>,
    pub num_frames: Option<i32>,
    pub debug: bool,
    pub force: bool,
    pub include_image: bool,
    pub only_draft: bool,
    pub position: Option<i32>,
    pub estimated_wait_seconds: Option<i32>,
    pub estimated_completion_time: Option<DateTime>,
    pub created_at: Option<DateTime>,
    pub started_at: Option<DateTime>,
    pub completed_at: Option<DateTime>,
}

impl QueueRow {
    fn read(row: &Row) -> Result<Self, tokio_postgres::Error> {
        let flag = |name| row.try_get::<_, Option<bool>>(name).map(|flag| flag == Some(true));
        Ok(Self {
            request_id: row.try_get("request_id")?,
            request_type: row.try_get("request_type")?,
            status: row.try_get("status")?,
            clip_id: row.try_get("clip_id")?,
            clip_url: row.try_get("clip_url")?,
            stream_username: row.try_get("stream_username")?,
            match_id: row.try_get("match_id")?,
            result_id: row.try_get("result_id")?,
            num_frames: row.try_get("num_frames")?,
            debug: flag("debug")?,
            force: flag("force")?,
            include_image: flag("include_image")?,
            only_draft: flag("only_draft")?,
            position: row.try_get("position")?,
            estimated_wait_seconds: row.try_get("estimated_wait_seconds")?,
            estimated_completion_time: row.try_get("estimated_completion_time")?,
            created_at: row.try_get("created_at")?,
            started_at: row.try_get("started_at")?,
            completed_at: row.try_get("completed_at")?,
        })
    }
}

/// What is known about a match.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchStatus {
    /// `completed`, `pending`, `processing`, `failed` or `draft`.
    pub status: String,
    pub clip_id: Option<String>,
    pub request_id: Option<String>,
}

pub struct NewRequest<'a> {
    pub request_type: &'a str,
    pub clip_id: Option<&'a str>,
    pub clip_url: Option<&'a str>,
    pub stream_username: Option<&'a str>,
    pub num_frames: i32,
    pub debug: bool,
    pub force: bool,
    pub include_image: bool,
    pub match_id: Option<&'a str>,
    pub only_draft: bool,
}

pub struct Queued {
    pub request_id: String,
    /// `None` when the database did not take the request.
    pub row: Option<QueueRow>,
    /// The request was already waiting or being worked on.
    pub deduplicated: bool,
}

/// A row of the list in `/queue/debug`.
pub struct Recent {
    pub request_id: String,
    pub request_type: String,
    pub status: String,
    pub clip_id: Option<String>,
    pub match_id: Option<String>,
    pub created_at: Option<DateTime>,
    pub started_at: Option<DateTime>,
    pub completed_at: Option<DateTime>,
}

pub struct Database {
    /// The error when `DATABASE_URL` cannot be read.
    config: Result<Config, String>,
    idle: Mutex<Vec<Client>>,
    slots: Semaphore,
    initialized: AtomicBool,
}

struct Connection<'a> {
    /// `None` only while it is given back.
    client: Option<Client>,
    database: &'a Database,
    _slot: SemaphorePermit<'a>,
}

impl Deref for Connection<'_> {
    type Target = Client;

    fn deref(&self) -> &Client {
        self.client.as_ref().expect("a connection is only empty when dropped")
    }
}

impl DerefMut for Connection<'_> {
    fn deref_mut(&mut self) -> &mut Client {
        self.client.as_mut().expect("a connection is only empty when dropped")
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        let Some(client) = self.client.take() else { return };
        let mut idle = self.database.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if !client.is_closed() && idle.len() < MAX_IDLE {
            idle.push(client);
        }
    }
}

impl Database {
    pub fn new(url: &str) -> Self {
        Self {
            // The error of the parser can quote the password.
            config: url.parse().map_err(|_| "DATABASE_URL is not a connection string".to_owned()),
            idle: Mutex::default(),
            slots: Semaphore::new(MAX_CONNECTIONS),
            initialized: AtomicBool::new(false),
        }
    }

    async fn open(&self) -> Result<Client, String> {
        let config = self.config.as_ref().map_err(Clone::clone)?;
        let limit = config.get_connect_timeout().copied().unwrap_or(CONNECT_TIMEOUT);
        let encryption = encryption().map_err(|error| error.to_string())?;
        let (client, connection) = tokio::time::timeout(limit, config.connect(encryption))
            .await
            .map_err(|_| "connection to server timed out".to_owned())?
            .map_err(|error| describe(&error))?;
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                LOG.warning(format!("A database connection was lost: {}", describe(&error)));
            }
        });
        Ok(client)
    }

    /// A working connection, or `None`.
    async fn connection(&self) -> Option<Connection<'_>> {
        let slot = self.slots.acquire().await.ok()?;
        // A database restart kills every idle connection, so discard until one works.
        for _ in 0..=MAX_CONNECTIONS {
            let idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner).pop();
            let client = match idle {
                Some(client) => client,
                None => match self.open().await {
                    Ok(client) => client,
                    Err(error) => {
                        LOG.error(format!("Error getting connection from pool: {error}"));
                        return None;
                    }
                },
            };
            match client.simple_query("SELECT 1").await {
                Ok(_) => {
                    return Some(Connection { client: Some(client), database: self, _slot: slot })
                }
                Err(error) => LOG.warning(format!(
                    "Connection validation failed, getting new connection: {}",
                    describe(&error)
                )),
            }
        }
        LOG.error("No working database connection after replacing every idle one");
        None
    }

    /// Creates what is missing. Every query does this until it has worked once.
    pub async fn initialize(&self) -> bool {
        if self.initialized.load(Ordering::Acquire) {
            return true;
        }
        let Some(mut connection) = self.connection().await else {
            LOG.error("Failed to connect to PostgreSQL");
            return false;
        };
        let created = async {
            let transaction = connection.transaction().await?;
            transaction.batch_execute(SCHEMA).await?;
            transaction.commit().await
        };
        match created.await {
            Ok(()) => {
                self.initialized.store(true, Ordering::Release);
                LOG.info("PostgreSQL client initialized successfully");
                true
            }
            Err(error) => {
                LOG.error(format!("Error initializing PostgreSQL: {}", describe(&error)));
                false
            }
        }
    }

    /// Runs the migrations that the `migrations` table does not list yet.
    pub async fn migrate(&self) -> bool {
        let Some(mut connection) = self.connection().await else {
            MIGRATION_LOG.error("Error running migrations: no database connection");
            return false;
        };
        let result = async {
            connection
                .batch_execute(
                    "CREATE TABLE IF NOT EXISTS migrations (
                        id SERIAL PRIMARY KEY,
                        name VARCHAR(255) NOT NULL,
                        applied_at TIMESTAMP WITH TIME ZONE DEFAULT CURRENT_TIMESTAMP
                    )",
                )
                .await?;
            let rows = connection.query("SELECT name FROM migrations", &[]).await?;
            let applied: Vec<String> =
                rows.iter().map(|row| row.try_get(0)).collect::<Result<_, _>>()?;
            for (name, statements) in MIGRATIONS {
                if applied.iter().any(|applied| applied == name) {
                    continue;
                }
                MIGRATION_LOG.info(format!("Applying migration: {name}"));
                let transaction = connection.transaction().await?;
                transaction.batch_execute(statements).await?;
                transaction.execute("INSERT INTO migrations (name) VALUES ($1)", &[&name]).await?;
                transaction.commit().await?;
                MIGRATION_LOG.info(format!("Successfully applied migration: {name}"));
            }
            Ok::<_, tokio_postgres::Error>(())
        };
        match result.await {
            Ok(()) => true,
            Err(error) => {
                MIGRATION_LOG.error(format!("Error running migrations: {}", describe(&error)));
                false
            }
        }
    }

    /// An initialized database and one of its connections.
    async fn ready(&self, action: &str) -> Option<Connection<'_>> {
        if !self.initialize().await {
            LOG.warning(format!("PostgreSQL not initialized, can't {action}"));
            return None;
        }
        let connection = self.connection().await;
        if connection.is_none() {
            LOG.error(format!("Failed to get database connection to {action}"));
        }
        connection
    }

    pub async fn clip_result(&self, clip_id: &str) -> Option<Value> {
        let connection = self.ready("fetch clip result").await?;
        let query = "SELECT results FROM clip_results WHERE clip_id = $1
            ORDER BY processed_at DESC LIMIT 1";
        let found = connection.query_opt(query, &[&clip_id]).await;
        let found = found.and_then(|row| row.map(|row| row.try_get(0)).transpose());
        logged(found, "Error getting clip result")?
    }

    /// Everything known about a match: the strategy and in-game results merged by hero slot,
    /// or else its draft.
    pub async fn match_result(&self, match_id: &str) -> Option<Value> {
        let rows = {
            let connection = self.ready("fetch clip result by match ID").await?;
            let query = "SELECT clip_id, clip_url, results FROM clip_results
                WHERE match_id = $1 AND COALESCE((results->>'is_draft')::boolean, FALSE) = FALSE
                ORDER BY processed_at DESC";
            let rows = connection.query(query, &[&match_id]).await;
            let rows = rows.and_then(|rows| {
                rows.iter().map(result_row).collect::<Result<Vec<_>, tokio_postgres::Error>>()
            });
            if let Ok(rows) = &rows {
                if rows.is_empty() {
                    let query = "SELECT clip_id, clip_url, results FROM clip_results
                        WHERE match_id = $1
                        AND COALESCE((results->>'is_draft')::boolean, FALSE) = TRUE
                        ORDER BY processed_at DESC LIMIT 1";
                    let draft = connection.query_opt(query, &[&match_id]).await;
                    let draft = draft.and_then(|row| row.map(|row| result_row(&row)).transpose());
                    return logged(draft, "Error getting clip result by match ID")?.map(with_clip);
                }
            }
            logged(rows, "Error getting clip result by match ID")?
        };
        let merged = merge_hero_slots(rows.iter().map(|(_, _, results)| results));
        let mut result = with_clip(rows.into_iter().next()?);
        if !result.is_object() {
            result = json!({});
        }
        let map = result.as_object_mut()?;
        if !merged.is_empty() {
            map.insert("players".to_owned(), players_from_heroes(&merged));
            map.insert("heroes".to_owned(), merged.into());
        }
        if let Some(draft) = self.latest_draft(match_id).await {
            let info = map.entry("draft_info").or_insert_with(|| json!({}));
            if let Some(info) = info.as_object_mut() {
                for key in ["captains", "draft_lane_names", "draft_player_order", "is_draft"] {
                    if let Some(value) = draft.get(key) {
                        info.insert(key.to_owned(), value.clone());
                    }
                }
            }
        }
        Some(result)
    }

    pub async fn latest_draft(&self, match_id: &str) -> Option<Value> {
        let connection = self.ready("fetch draft for match").await?;
        let query = "SELECT clip_id, clip_url, results FROM clip_results
            WHERE match_id = $1 AND (results->>'is_draft')::boolean = TRUE
            ORDER BY processed_at DESC LIMIT 1";
        let found = connection.query_opt(query, &[&match_id]).await;
        let found = found.and_then(|row| row.map(|row| result_row(&row)).transpose());
        logged(found, "Error getting latest draft for match")?.map(with_clip)
    }

    /// `None` when nothing is known about the match, or the database cannot say.
    pub async fn match_status(&self, match_id: &str) -> Option<MatchStatus> {
        let connection = self.ready("check match processing status").await?;
        // A result counts only if it has heroes, so a rejected frame does not stop a later clip.
        let completed = "SELECT clip_id FROM clip_results
            WHERE match_id = $1 AND COALESCE((results->>'is_draft')::boolean, FALSE) = FALSE
            AND jsonb_array_length(COALESCE(results->'heroes', '[]'::jsonb)) > 0
            ORDER BY processed_at DESC LIMIT 1";
        let active = "SELECT request_id, clip_id, status FROM processing_queue
            WHERE match_id = $1 AND status IN ('pending', 'processing')
            ORDER BY CASE WHEN status = 'processing' THEN 0 WHEN status = 'pending' THEN 1 END,
            created_at ASC LIMIT 1";
        let failed = "SELECT request_id, clip_id FROM processing_queue
            WHERE match_id = $1 AND status = 'failed' ORDER BY completed_at DESC LIMIT 1";
        let draft = "SELECT clip_id FROM clip_results
            WHERE match_id = $1 AND COALESCE((results->>'is_draft')::boolean, FALSE) = TRUE
            ORDER BY processed_at DESC LIMIT 1";
        let status = |status: &str, clip_id, request_id| MatchStatus {
            status: status.to_owned(),
            clip_id,
            request_id,
        };
        let found = async {
            if let Some(row) = connection.query_opt(completed, &[&match_id]).await? {
                return Ok(Some(status("completed", row.try_get(0)?, None)));
            }
            if let Some(row) = connection.query_opt(active, &[&match_id]).await? {
                let state: String = row.try_get(2)?;
                return Ok(Some(status(&state, row.try_get(1)?, row.try_get(0)?)));
            }
            if let Some(row) = connection.query_opt(failed, &[&match_id]).await? {
                return Ok(Some(status("failed", row.try_get(1)?, row.try_get(0)?)));
            }
            let row = connection.query_opt(draft, &[&match_id]).await?;
            row.map(|row| Ok(status("draft", row.try_get(0)?, None))).transpose()
        };
        logged::<_, tokio_postgres::Error>(found.await, "Error checking match processing status")?
    }

    pub async fn save_clip_result(
        &self,
        clip_id: &str,
        clip_url: &str,
        result: &Value,
        processing_time: Option<f64>,
        match_id: Option<&str>,
    ) -> bool {
        let Some(connection) = self.ready("save clip result").await else { return false };
        let query = "INSERT INTO clip_results (
                clip_id, clip_url, results, processing_time_seconds, match_id, processed_at
            ) VALUES ($1, $2, $3, $4, $5, NOW())
            ON CONFLICT (clip_id) DO UPDATE SET
                clip_url = EXCLUDED.clip_url,
                results = EXCLUDED.results,
                processing_time_seconds = EXCLUDED.processing_time_seconds,
                match_id = EXCLUDED.match_id,
                processed_at = NOW()";
        let saved = connection
            .execute(query, &[&clip_id, &clip_url, result, &processing_time, &match_id])
            .await;
        logged(saved, "Error saving clip result").is_some()
    }

    /// Seconds that a request of this type has taken on average.
    async fn average_processing_time(&self, request_type: &str) -> f64 {
        let fallback = if request_type == "clip" { 15.0 } else { 25.0 };
        let Some(connection) = self.ready("get average processing time").await else {
            return fallback;
        };
        let query = if request_type == "stream" {
            "SELECT AVG(EXTRACT(EPOCH FROM (completed_at - started_at)))::float8
             FROM processing_queue WHERE request_type = 'stream' AND status = 'completed'
             AND started_at IS NOT NULL AND completed_at IS NOT NULL"
        } else {
            "SELECT AVG(processing_time_seconds) FROM clip_results
             WHERE processing_time_seconds IS NOT NULL"
        };
        let average = connection.query_one(query, &[]).await;
        let average = average.and_then(|row| row.try_get::<_, Option<f64>>(0));
        logged(average, "Error getting average processing time").flatten().unwrap_or(fallback)
    }

    pub async fn add_to_queue(&self, request: &NewRequest<'_>) -> Queued {
        let request_id = Uuid::new_v4().to_string();
        let refused = |request_id| Queued { request_id, row: None, deduplicated: false };
        if !self.initialize().await {
            LOG.warning("PostgreSQL not initialized, can't add to queue");
            return refused(request_id);
        }
        let average = self.average_processing_time(request.request_type).await;
        let Some(mut connection) = self.ready("add to queue").await else {
            return refused(request_id);
        };
        match insert(&mut connection, request, &request_id, average).await {
            Ok((row, deduplicated)) => {
                if deduplicated {
                    LOG.info("Returning existing queue entry");
                } else {
                    LOG.info(format!(
                        "Added {} request to queue: {request_id}",
                        request.request_type
                    ));
                }
                Queued { request_id: row.request_id.clone(), row: Some(row), deduplicated }
            }
            Err(error) => {
                LOG.error(format!("Error adding to queue: {}", describe(&error)));
                refused(request_id)
            }
        }
    }

    /// Sets the status of a request: `processing`, `completed` or `failed`. A finished one
    /// moves the rest of the queue up.
    pub async fn update_status(
        &self,
        request_id: &str,
        status: &str,
        result_id: Option<&str>,
        failure_reason: Option<&str>,
    ) -> bool {
        let Some(mut connection) = self.ready("update queue").await else { return false };
        let updated = async {
            let transaction = connection.transaction().await?;
            let now = now();
            match status {
                "processing" => {
                    let query = "UPDATE processing_queue SET status = $1, started_at = $2
                        WHERE request_id = $3";
                    transaction.execute(query, &[&status, &now, &request_id]).await?;
                }
                "failed" => {
                    let query = "UPDATE processing_queue
                        SET status = $1, completed_at = $2, result_id = $3, failure_reason = $4
                        WHERE request_id = $5";
                    let values: [&(dyn tokio_postgres::types::ToSql + Sync); 5] =
                        [&status, &now, &result_id, &failure_reason, &request_id];
                    transaction.execute(query, &values).await?;
                }
                _ => {
                    let query = "UPDATE processing_queue
                        SET status = $1, completed_at = $2, result_id = $3
                        WHERE request_id = $4";
                    transaction.execute(query, &[&status, &now, &result_id, &request_id]).await?;
                }
            }
            if status != "processing" {
                transaction.batch_execute(MOVE_UP).await?;
            }
            transaction.commit().await
        };
        let updated: Result<(), tokio_postgres::Error> = updated.await;
        logged(updated, "Error updating queue status").is_some()
    }

    /// Puts a request back to wait, unless it has used up its retries.
    pub async fn requeue_for_retry(&self, request_id: &str, delay_seconds: f64) -> bool {
        let Some(connection) = self.ready("requeue request").await else { return false };
        let query = "UPDATE processing_queue
            SET status = 'pending', started_at = NULL,
                retry_count = COALESCE(retry_count, 0) + 1,
                not_before = CURRENT_TIMESTAMP + ($1::float8 * interval '1 second')
            WHERE request_id = $2 AND COALESCE(retry_count, 0) < 6";
        let updated = connection.execute(query, &[&delay_seconds, &request_id]).await;
        let requeued = logged(updated, "Error re-queueing request").is_some_and(|rows| rows > 0);
        if requeued {
            LOG.info(format!("Re-queued request {request_id} for retry in {delay_seconds}s"));
        }
        requeued
    }

    /// Failed clip requests worth another try: the failure may have passed, and no other
    /// clip has answered for the match.
    pub async fn recent_failed_clips(&self) -> Vec<String> {
        let Some(connection) = self.ready("fetch failed clips").await else { return Vec::new() };
        let query = "SELECT q.request_id FROM processing_queue q
            WHERE q.status = 'failed' AND q.failure_reason = 'transient'
              AND q.request_type IN ('clip', 'clip_in_game')
              AND q.created_at > now() - interval '2 hours'
              AND COALESCE(q.retry_count, 0) < 6
              AND q.match_id IS NOT NULL
              AND NOT EXISTS (SELECT 1 FROM clip_results r WHERE r.match_id = q.match_id)
            ORDER BY q.created_at ASC LIMIT 50";
        let rows = connection.query(query, &[]).await;
        let ids = rows.and_then(|rows| rows.iter().map(|row| row.try_get(0)).collect());
        logged(ids, "Error fetching recent failed clips").unwrap_or_default()
    }

    pub async fn queue_row(&self, request_id: &str) -> Option<QueueRow> {
        let connection = self.ready("get queue status").await?;
        let query = "SELECT * FROM processing_queue WHERE request_id = $1";
        let found = connection.query_opt(query, &[&request_id]).await;
        let found = found.and_then(|row| row.map(|row| QueueRow::read(&row)).transpose());
        logged(found, "Error getting queue status")?
    }

    pub async fn next_pending(&self) -> Option<QueueRow> {
        let connection = self.ready("get next request").await?;
        let query = "SELECT * FROM processing_queue WHERE status = 'pending'
            AND (not_before IS NULL OR not_before <= CURRENT_TIMESTAMP)
            ORDER BY position ASC LIMIT 1";
        let found = connection.query_opt(query, &[]).await;
        let found = found.and_then(|row| row.map(|row| QueueRow::read(&row)).transpose());
        logged(found, "Error getting next pending request")?
    }

    /// Fails the requests that have been in work since before `threshold`, and returns them.
    pub async fn reset_stuck(&self, threshold: DateTime) -> Result<Vec<String>, String> {
        let mut connection = self.connection().await.ok_or("no database connection")?;
        let reset = async {
            let transaction = connection.transaction().await?;
            let mut ids = Vec::new();
            for condition in ["started_at < $1", "started_at IS NULL AND created_at < $1"] {
                let query = format!(
                    "UPDATE processing_queue SET status = 'failed', completed_at = NOW()
                     WHERE status = 'processing' AND {condition} RETURNING request_id"
                );
                for row in transaction.query(&query, &[&threshold]).await? {
                    ids.push(row.try_get(0)?);
                }
            }
            transaction.commit().await?;
            Ok::<_, tokio_postgres::Error>(ids)
        };
        reset.await.map_err(|error| describe(&error))
    }

    /// The number of requests with each status, and the ten newest.
    pub async fn queue_overview(&self) -> Result<(Vec<(String, i64)>, Vec<Recent>), String> {
        let connection = self.connection().await.ok_or("no database connection")?;
        let overview = async {
            let counts = "SELECT status, COUNT(*) FROM processing_queue GROUP BY status";
            let counts = connection
                .query(counts, &[])
                .await?
                .iter()
                .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
                .collect::<Result<_, tokio_postgres::Error>>()?;
            let recent = "SELECT request_id, request_type, status, created_at, started_at,
                completed_at, clip_id, match_id FROM processing_queue
                ORDER BY created_at DESC LIMIT 10";
            let recent = connection
                .query(recent, &[])
                .await?
                .iter()
                .map(|row| {
                    Ok(Recent {
                        request_id: row.try_get(0)?,
                        request_type: row.try_get(1)?,
                        status: row.try_get(2)?,
                        created_at: row.try_get(3)?,
                        started_at: row.try_get(4)?,
                        completed_at: row.try_get(5)?,
                        clip_id: row.try_get(6)?,
                        match_id: row.try_get(7)?,
                    })
                })
                .collect::<Result<_, tokio_postgres::Error>>()?;
            Ok::<_, tokio_postgres::Error>((counts, recent))
        };
        overview.await.map_err(|error| describe(&error))
    }
}

/// Moves the waiting requests up after one has finished.
const MOVE_UP: &str = "
UPDATE processing_queue AS q
SET position = q.position - 1,
    estimated_wait_seconds = q.estimated_wait_seconds -
    (SELECT COALESCE(AVG(EXTRACT(EPOCH FROM (completed_at - started_at))), 15)
     FROM processing_queue
     WHERE status = 'completed' AND request_type = t.request_type
     LIMIT 1),
    estimated_completion_time = NOW() +
    (interval '1 second' * (q.position - 1) *
    (SELECT COALESCE(AVG(EXTRACT(EPOCH FROM (completed_at - started_at))), 15)
     FROM processing_queue
     WHERE status = 'completed' AND request_type = t.request_type
     LIMIT 1))
FROM processing_queue AS t
WHERE q.request_id = t.request_id
AND q.status = 'pending'
AND q.position > 1";

/// The waiting request that this one repeats, or else a new row.
async fn insert(
    client: &mut Client,
    request: &NewRequest<'_>,
    request_id: &str,
    average: f64,
) -> Result<(QueueRow, bool), tokio_postgres::Error> {
    let transaction = client.transaction().await?;
    let is_clip = request.request_type != "stream";
    let waiting = if is_clip {
        match request.clip_id.filter(|id| !id.is_empty()) {
            Some(clip_id) => {
                let query = "SELECT * FROM processing_queue WHERE clip_id = $1
                    AND status IN ('pending', 'processing')
                    AND COALESCE(only_draft, FALSE) = $2 LIMIT 1";
                transaction.query_opt(query, &[&clip_id, &request.only_draft]).await?
            }
            None => None,
        }
    } else {
        let query = "SELECT * FROM processing_queue WHERE stream_username = $1
            AND status IN ('pending', 'processing') LIMIT 1";
        transaction.query_opt(query, &[&request.stream_username]).await?
    };
    if let Some(row) = waiting {
        return Ok((QueueRow::read(&row)?, true));
    }
    // One draft per match is enough, whichever clip it is read from.
    let match_id = request.match_id.filter(|id| !id.is_empty());
    if let Some(match_id) = match_id.filter(|_| is_clip && request.only_draft) {
        let query = "SELECT * FROM processing_queue WHERE match_id = $1
            AND status IN ('pending', 'processing') AND COALESCE(only_draft, FALSE) = TRUE
            ORDER BY created_at DESC LIMIT 1";
        if let Some(row) = transaction.query_opt(query, &[&match_id]).await? {
            return Ok((QueueRow::read(&row)?, true));
        }
    }

    let pending = "SELECT COUNT(*) FROM processing_queue WHERE status = 'pending'";
    let position = transaction.query_one(pending, &[]).await?.try_get::<_, i64>(0)? + 1;
    let position = i32::try_from(position).unwrap_or(i32::MAX);
    let wait = f64::from(position) * average;
    let now = now();
    let done = SignedDuration::try_from_secs_f64(wait)
        .ok()
        .and_then(|wait| now.checked_add(wait).ok())
        .unwrap_or(now);
    let query = "INSERT INTO processing_queue (
            request_id, clip_id, clip_url, stream_username, num_frames, debug, force,
            include_image, request_type, status, created_at, position,
            estimated_completion_time, estimated_wait_seconds, match_id, only_draft
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'pending', $10, $11, $12,
            $13::text::numeric, $14, $15)
        RETURNING *";
    let row = transaction
        .query_one(
            query,
            &[
                &request_id,
                &request.clip_id,
                &request.clip_url,
                &request.stream_username,
                &request.num_frames,
                &request.debug,
                &request.force,
                &request.include_image,
                &request.request_type,
                &now,
                &position,
                &done,
                &float_repr(wait),
                &request.match_id,
                &request.only_draft,
            ],
        )
        .await?;
    let row = QueueRow::read(&row)?;
    transaction.commit().await?;
    Ok((row, false))
}

/// Encrypts when the server offers it, without asking who it is, as libpq does by default.
fn encryption() -> Result<MakeTlsConnector, ErrorStack> {
    let mut connector = SslConnector::builder(SslMethod::tls_client())?;
    connector.set_verify(SslVerifyMode::NONE);
    Ok(MakeTlsConnector::new(connector.build()))
}

/// What can be logged about a database error: the server's message, not the statement.
fn describe(error: &tokio_postgres::Error) -> String {
    match error.as_db_error() {
        Some(error) => error.message().to_owned(),
        None => error.to_string(),
    }
}

fn logged<T, E>(result: Result<T, E>, message: &str) -> Option<T>
where
    E: std::borrow::Borrow<tokio_postgres::Error>,
{
    result.map_err(|error| LOG.error(format!("{message}: {}", describe(error.borrow())))).ok()
}

/// The clip, its address and the result of a row.
fn result_row(row: &Row) -> Result<(String, String, Value), tokio_postgres::Error> {
    Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?))
}

fn with_clip((clip_id, clip_url, mut result): (String, String, Value)) -> Value {
    if let Some(map) = result.as_object_mut() {
        map.insert("clip_id".to_owned(), clip_id.into());
        map.insert("clip_url".to_owned(), clip_url.into());
    }
    result
}

/// One hero for each slot from several results, which are ordered newest first: the best
/// score wins, and an in-game read wins a tie. The name and the rank come from the best
/// result that has them.
fn merge_hero_slots<'a>(results: impl Iterator<Item = &'a Value>) -> Vec<Value> {
    struct Slot<'a> {
        team: &'a Value,
        position: &'a Value,
        best: (f64, bool, &'a Map<String, Value>),
        name: Option<(f64, &'a Value)>,
        rank: Option<(f64, &'a Value)>,
    }

    let mut slots: Vec<Slot> = Vec::new();
    for result in results {
        let in_game = result.get("detection_source") == Some(&Value::from("in_game"));
        let heroes = result.get("heroes").and_then(Value::as_array);
        for hero in heroes.into_iter().flatten().filter_map(Value::as_object) {
            let present = |key| hero.get(key).filter(|value| !value.is_null());
            let (Some(team), Some(position)) = (present("team"), present("position")) else {
                continue;
            };
            let score = present("match_score").and_then(Value::as_f64).unwrap_or(0.0);
            let index =
                slots.iter().position(|slot| slot.team == team && slot.position == position);
            let slot = match index {
                Some(index) => {
                    let slot = &mut slots[index];
                    if score > slot.best.0 || (score == slot.best.0 && in_game && !slot.best.1) {
                        slot.best = (score, in_game, hero);
                    }
                    slot
                }
                None => {
                    let best = (score, in_game, hero);
                    slots.push(Slot { team, position, best, name: None, rank: None });
                    slots.last_mut().expect("just added")
                }
            };
            if let Some(name) = hero.get("player_name").filter(|name| truthy(name)) {
                if slot.name.is_none_or(|(held, _)| score > held) {
                    slot.name = Some((score, name));
                }
            }
            if let Some(rank) = present("rank") {
                if slot.rank.is_none_or(|(held, _)| score > held) {
                    slot.rank = Some((score, rank));
                }
            }
        }
    }
    slots.sort_by_key(|slot| (slot.team == "Dire", slot.position.as_i64()));
    slots
        .into_iter()
        .map(|slot| {
            let mut hero = slot.best.2.clone();
            if !hero.get("player_name").is_some_and(truthy) {
                if let Some((_, name)) = slot.name {
                    hero.insert("player_name".to_owned(), name.clone());
                }
            }
            if hero.get("rank").is_none_or(Value::is_null) {
                if let Some((_, rank)) = slot.rank {
                    hero.insert("rank".to_owned(), rank.clone());
                }
            }
            Value::Object(hero)
        })
        .collect()
}

/// The `players` of merged heroes.
fn players_from_heroes(heroes: &[Value]) -> Value {
    let player = |hero: &Value| {
        let field = |key| hero.get(key).cloned().unwrap_or(Value::Null);
        let position = hero.get("position").and_then(Value::as_i64).unwrap_or(0) + 1;
        let mut player = Map::new();
        player.insert("position".to_owned(), position.into());
        player.insert("team".to_owned(), field("team"));
        player.insert("hero".to_owned(), field("hero_localized_name"));
        player.insert("hero_id".to_owned(), field("hero_id"));
        for key in ["rank", "player_name"] {
            if let Some(value) = hero.get(key) {
                player.insert(key.to_owned(), value.clone());
            }
        }
        if hero.get("low_confidence").is_some_and(truthy) {
            player.insert("low_confidence".to_owned(), true.into());
        }
        Value::Object(player)
    };
    heroes.iter().map(player).collect()
}

#[cfg(test)]
mod tests;
