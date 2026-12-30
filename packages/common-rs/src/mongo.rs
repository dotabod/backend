//! Reads and writes the MongoDB collections that the services share.

use std::fmt;

use mongodb::bson::{serialize_to_document, Document};
use mongodb::{Client, Database};
use serde_json::Value;
use tokio::sync::OnceCell;

/// Holds no addresses or credentials.
#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<mongodb::error::Error> for Error {
    fn from(error: mongodb::error::Error) -> Self {
        // Its message lists the servers, so only the kind of failure is kept.
        let kind = format!("{:?}", error.kind);
        let name = kind.split(|c: char| !c.is_ascii_alphanumeric()).next();
        Self(format!("MongoDB failed: {}", name.unwrap_or_default()))
    }
}

/// Connects on first use. Later outages end by themselves.
pub struct Mongo {
    url: String,
    database: OnceCell<Database>,
}

impl Mongo {
    pub fn new(url: &str) -> Self {
        Self { url: url.to_owned(), database: OnceCell::new() }
    }

    /// The database named in the address, or `test` like in Node.
    pub async fn database(&self) -> Result<&Database, Error> {
        let connect = || async {
            let client = Client::with_uri_str(&self.url).await?;
            Ok::<_, Error>(client.default_database().unwrap_or_else(|| client.database("test")))
        };
        self.database.get_or_try_init(connect).await
    }

    pub async fn find_one(
        &self,
        collection: &str,
        filter: Value,
    ) -> Result<Option<Value>, Error> {
        let database = self.database().await?;
        Ok(database.collection::<Value>(collection).find_one(document(&filter)?).await?)
    }

    pub async fn find(&self, collection: &str, filter: Value) -> Result<Vec<Value>, Error> {
        let database = self.database().await?;
        let mut cursor = database.collection::<Value>(collection).find(document(&filter)?).await?;
        let mut found = Vec::new();
        while cursor.advance().await? {
            found.push(cursor.deserialize_current()?);
        }
        Ok(found)
    }
}

/// Turns a filter written as JSON into the form that the driver takes.
pub fn document(filter: &Value) -> Result<Document, Error> {
    serialize_to_document(filter).map_err(|_| Error("invalid MongoDB filter".to_owned()))
}
