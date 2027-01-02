//! Reads and writes Supabase tables through its REST API.

use std::fmt;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_RANGE};
use reqwest::{Client, Method, RequestBuilder, Response};
use serde_json::Value;
use tokio::time::sleep;

const TIMEOUT: Duration = Duration::from_secs(15);
/// How often a read is repeated, as the JavaScript client does.
const READ_RETRIES: u32 = 3;
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// Conditions such as `("matchId", "eq.7")`, and options such as `("limit", "1")`.
pub type Query<'a> = [(&'a str, &'a str)];

#[derive(Debug)]
pub struct Error {
    /// The Postgres or PostgREST code. `None` if the database did not answer.
    pub code: Option<String>,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code.as_deref().unwrap_or("no code"), self.message)
    }
}

impl std::error::Error for Error {}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        // The address holds user IDs, which are also overlay and GSI tokens.
        Self { code: None, message: error.without_url().to_string() }
    }
}

pub struct Database {
    http: Client,
    rest: String,
}

impl Database {
    pub fn new(url: &str, secret: &str) -> Result<Self, Error> {
        let secret_header = |text: &str| {
            let mut value = HeaderValue::from_str(text).map_err(|error| Error {
                code: None,
                message: format!("invalid database secret: {error}"),
            })?;
            value.set_sensitive(true);
            Ok::<_, Error>(value)
        };
        let mut headers = HeaderMap::new();
        headers.insert("apikey", secret_header(secret)?);
        headers.insert(AUTHORIZATION, secret_header(&format!("Bearer {secret}"))?);
        Ok(Self {
            http: Client::builder().default_headers(headers).timeout(TIMEOUT).build()?,
            rest: format!("{}/rest/v1", url.trim_end_matches('/')),
        })
    }

    /// Repeated while the database restarts or cannot be reached. Writes are not, because they may
    /// have taken effect.
    pub async fn select(&self, table: &str, query: &Query<'_>) -> Result<Vec<Value>, Error> {
        let mut retries = 0;
        let response = loop {
            let result = self.request(Method::GET, table).query(query).send().await;
            let may_recover = match &result {
                Ok(response) => matches!(response.status().as_u16(), 503 | 520),
                // Waiting that long once is enough.
                Err(error) => !error.is_timeout(),
            };
            if !may_recover || retries == READ_RETRIES {
                break result?;
            }
            sleep(RETRY_AFTER * 2_u32.pow(retries)).await;
            retries += 1;
        };
        rows(read(response).await?)
    }

    /// Counts the rows without fetching them.
    pub async fn count(&self, table: &str, query: &Query<'_>) -> Result<u64, Error> {
        let request = self.request(Method::HEAD, table).query(query);
        let response = request.header("Prefer", "count=exact").send().await?;
        // A HEAD reply has no body to explain a failure.
        let fail = |message: String| Error { code: None, message };
        if !response.status().is_success() {
            return Err(fail(response.status().to_string()));
        }
        // Looks like `0-24/3573`, or `*/0` without rows.
        let range = response.headers().get(CONTENT_RANGE).and_then(|range| range.to_str().ok());
        let total = range.and_then(|range| range.rsplit_once('/')?.1.parse().ok());
        total.ok_or_else(|| fail("the answer has no count".to_owned()))
    }

    pub async fn insert(&self, table: &str, row: &Value) -> Result<(), Error> {
        let request = self.request(Method::POST, table).header("Prefer", "return=minimal");
        send(request.json(row)).await.map(drop)
    }

    /// Returns the changed rows, so a caller can tell whether its conditions still held.
    pub async fn update(
        &self,
        table: &str,
        query: &Query<'_>,
        changes: &Value,
    ) -> Result<Vec<Value>, Error> {
        // Without conditions this would change the whole table.
        if query.is_empty() {
            return Err(Error { code: None, message: "update without conditions".to_owned() });
        }
        let request = self.request(Method::PATCH, table).query(query);
        rows(send(request.header("Prefer", "return=representation").json(changes)).await?)
    }

    /// Inserts rows, or replaces those that match on the `conflict` columns.
    pub async fn upsert(&self, table: &str, conflict: &str, rows: &Value) -> Result<(), Error> {
        let request = self.request(Method::POST, table).query(&[("on_conflict", conflict)]);
        let request = request.header("Prefer", "resolution=merge-duplicates,return=minimal");
        send(request.json(rows)).await.map(drop)
    }

    /// Inserts a row unless it exists. Returns whether it was inserted.
    pub async fn insert_once(
        &self,
        table: &str,
        conflict: &str,
        row: &Value,
    ) -> Result<bool, Error> {
        let request = self.request(Method::POST, table).query(&[("on_conflict", conflict)]);
        let request =
            request.header("Prefer", "resolution=ignore-duplicates,return=representation");
        Ok(!rows(send(request.json(row)).await?)?.is_empty())
    }

    pub async fn call(&self, function: &str, arguments: &Value) -> Result<Vec<Value>, Error> {
        let request = self.request(Method::POST, &format!("rpc/{function}"));
        rows(send(request.json(arguments)).await?)
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http.request(method, format!("{}/{path}", self.rest))
    }
}

async fn send(request: RequestBuilder) -> Result<String, Error> {
    read(request.send().await?).await
}

async fn read(response: Response) -> Result<String, Error> {
    let status = response.status();
    let text = response.text().await?;
    if status.is_success() {
        return Ok(text);
    }
    // A gateway error is a web page. Its details can hold row contents, so they are left out.
    let body: Value = serde_json::from_str(&text).unwrap_or_default();
    Err(Error {
        code: body["code"].as_str().map(str::to_owned),
        message: body["message"].as_str().map_or_else(|| status.to_string(), str::to_owned),
    })
}

fn rows(text: String) -> Result<Vec<Value>, Error> {
    serde_json::from_str(&text)
        .map_err(|_| Error { code: None, message: "the answer is not a list of rows".to_owned() })
}
