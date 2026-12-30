//! Match state kept in Redis. Port of `redis-client.ts`.
//!
//! Commands fail at once while Redis is away. Waiting would pile up one command per packet.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dotabod_common::log;
use redis::aio::MultiplexedConnection;
use redis::io::tcp::TcpSettings;
use redis::{
    cmd, pipe, AsyncConnectionConfig, Client, Cmd, FromRedisValue, IntoConnectionInfo, RedisResult,
};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

#[derive(Clone, Copy)]
pub struct Timing {
    pub ping_every: Duration,
    pub reply_within: Duration,
    pub retry_after: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            ping_every: Duration::from_secs(5),
            reply_within: Duration::from_secs(10),
            retry_after: Duration::from_millis(500),
        }
    }
}

pub struct Store {
    client: Client,
    connection: Mutex<Option<MultiplexedConnection>>,
    suspect: Notify,
    timing: Timing,
}

impl Store {
    /// Returns once the first attempt to connect is over. Outages, including one at the start,
    /// are retried until Redis returns. Fails only if `url` is invalid.
    pub async fn connect(url: &str, timing: Timing) -> RedisResult<Arc<Self>> {
        // Otherwise the system holds each command back until the last one is confirmed, which
        // takes 40 ms.
        let address = url.into_connection_info()?;
        let address = address.set_tcp_settings(TcpSettings::default().set_nodelay(true));
        let store = Arc::new(Self {
            client: Client::open(address)?,
            connection: Mutex::default(),
            suspect: Notify::new(),
            timing,
        });
        match store.open().await {
            Ok(connection) => *store.connection() = Some(connection),
            Err(error) => {
                log::error("REDIS CONNECT ERR", json!({ "error": error.to_string() }));
            }
        }
        let supervisor = Arc::downgrade(&store);
        tokio::spawn(async move {
            while let Some(store) = supervisor.upgrade() {
                store.check().await;
            }
        });
        Ok(store)
    }

    pub fn is_ready(&self) -> bool {
        self.connection().is_some()
    }

    pub async fn get(&self, key: &str) -> RedisResult<Option<String>> {
        self.run(cmd("GET").arg(key)).await
    }

    pub async fn get_number(&self, key: &str) -> RedisResult<Option<f64>> {
        Ok(self.get(key).await?.and_then(|text| text.parse().ok()))
    }

    pub async fn set(&self, key: &str, value: &str) -> RedisResult<()> {
        self.run(cmd("SET").arg(key).arg(value)).await
    }

    pub async fn set_for(&self, key: &str, seconds: u64, value: &str) -> RedisResult<()> {
        self.run(cmd("SETEX").arg(key).arg(seconds).arg(value)).await
    }

    pub async fn expire(&self, key: &str, seconds: u64) -> RedisResult<()> {
        self.run(cmd("EXPIRE").arg(key).arg(seconds)).await
    }

    pub async fn get_json(&self, key: &str) -> RedisResult<Option<Value>> {
        let text: Option<String> = self.run(cmd("JSON.GET").arg(key)).await?;
        Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
    }

    pub async fn set_json(&self, key: &str, value: &Value) -> RedisResult<()> {
        self.run(cmd("JSON.SET").arg(key).arg("$").arg(value.to_string())).await
    }

    /// Reads both at the same moment.
    pub async fn get_two(&self, keys: &[String; 2]) -> RedisResult<[Option<String>; 2]> {
        self.run(cmd("MGET").arg(keys)).await
    }

    /// Stores all of the values or none of them.
    pub async fn set_all(&self, values: &[(String, impl AsRef<str>)]) -> RedisResult<()> {
        let mut transaction = pipe();
        transaction.atomic();
        for (key, value) in values {
            transaction.set(key, value.as_ref()).ignore();
        }
        let mut connection = self.current()?;
        self.watch(transaction.query_async(&mut connection).await)
    }

    /// Adds a member to a set that is sorted by time.
    pub async fn add_timed(&self, key: &str, member: &str, at: i64) -> RedisResult<()> {
        self.run(cmd("ZADD").arg(key).arg(at).arg(member)).await
    }

    /// Returns whether the member was there.
    pub async fn remove_timed(&self, key: &str, member: &str) -> RedisResult<bool> {
        self.run(cmd("ZREM").arg(key).arg(member)).await
    }

    pub async fn timed(&self, key: &str) -> RedisResult<Vec<String>> {
        self.run(cmd("ZRANGEBYSCORE").arg(key).arg("-inf").arg("+inf")).await
    }

    /// Deletes all of the keys or none of them.
    pub async fn delete(&self, keys: &[String]) -> RedisResult<()> {
        let mut transaction = pipe();
        transaction.atomic();
        for key in keys {
            transaction.del(key).ignore();
        }
        let mut connection = self.current()?;
        self.watch(transaction.query_async(&mut connection).await)
    }

    /// Calls `found` for every key that matches `pattern`.
    pub async fn scan(&self, pattern: &str, mut found: impl FnMut(&str)) -> RedisResult<()> {
        let mut cursor = 0_u64;
        loop {
            let mut scan = cmd("SCAN");
            scan.arg(cursor).arg("MATCH").arg(pattern).arg("COUNT").arg(500);
            let (next, keys): (u64, Vec<String>) = self.run(&scan).await?;
            keys.iter().for_each(|key| found(key));
            if next == 0 {
                return Ok(());
            }
            cursor = next;
        }
    }

    async fn run<T: FromRedisValue>(&self, command: &Cmd) -> RedisResult<T> {
        let mut connection = self.current()?;
        self.watch(command.query_async(&mut connection).await)
    }

    /// Has a failed connection checked now instead of at the next ping.
    fn watch<T>(&self, result: RedisResult<T>) -> RedisResult<T> {
        if result.as_ref().is_err_and(|error| error.is_io_error() || error.is_timeout()) {
            self.suspect.notify_one();
        }
        result
    }

    fn connection(&self) -> MutexGuard<'_, Option<MultiplexedConnection>> {
        self.connection.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current(&self) -> RedisResult<MultiplexedConnection> {
        let connection = self.connection().clone();
        connection.ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected).into())
    }

    async fn open(&self) -> RedisResult<MultiplexedConnection> {
        let config = AsyncConnectionConfig::new()
            .set_connection_timeout(Some(self.timing.reply_within))
            .set_response_timeout(Some(self.timing.reply_within));
        let mut connection =
            self.client.get_multiplexed_async_connection_with_config(&config).await?;
        // A server that accepts connections may still not answer.
        cmd("PING").query_async::<()>(&mut connection).await?;
        Ok(connection)
    }

    async fn check(&self) {
        if self.is_ready() {
            // Either way it is time to ping.
            let _ = timeout(self.timing.ping_every, self.suspect.notified()).await;
            let Err(error) = self.run::<()>(&cmd("PING")).await else {
                return;
            };
            *self.connection() = None;
            // Logged once per outage, not once per retry.
            let fields = json!({ "connection": "client", "error": error.to_string() });
            log::error("Redis connection lost", fields);
        }
        let connection = loop {
            sleep(self.timing.retry_after).await;
            if let Ok(connection) = self.open().await {
                break connection;
            }
        };
        *self.connection() = Some(connection);
        log::info("Redis connection restored", json!({ "connection": "client" }));
    }
}
