//! Reads and writes the MongoDB collections that the services share.

use std::fmt;

use mongodb::bson::{serialize_to_document, Document};
use mongodb::{Client, Cursor, Database};
use serde_json::{json, Value};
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

    pub async fn find_one(&self, collection: &str, filter: Value) -> Result<Option<Value>, Error> {
        let database = self.database().await?;
        Ok(database.collection::<Value>(collection).find_one(document(&filter)?).await?)
    }

    pub async fn find(&self, collection: &str, filter: Value) -> Result<Vec<Value>, Error> {
        let database = self.database().await?;
        let documents = database.collection::<Value>(collection);
        read(documents.find(document(&filter)?).await?).await
    }

    /// The documents that were created last, newest first.
    pub async fn latest(
        &self,
        collection: &str,
        filter: Value,
        limit: i64,
    ) -> Result<Vec<Value>, Error> {
        let database = self.database().await?;
        let documents = database.collection::<Value>(collection);
        let newest_first = document(&json!({ "createdAt": -1 }))?;
        let find = documents.find(document(&filter)?).sort(newest_first).limit(limit);
        read(find.await?).await
    }

    /// Changes the document that matches, or adds one. Also sets when that was.
    pub async fn upsert(
        &self,
        collection: &str,
        filter: Value,
        values: Value,
    ) -> Result<(), Error> {
        let database = self.database().await?;
        let changes = json!({ "$currentDate": { "createdAt": true }, "$set": values });
        let documents = database.collection::<Value>(collection);
        documents.update_one(document(&filter)?, document(&changes)?).upsert(true).await?;
        Ok(())
    }

    /// Returns whether there was a document to delete.
    pub async fn delete_one(&self, collection: &str, filter: Value) -> Result<bool, Error> {
        let database = self.database().await?;
        let documents = database.collection::<Value>(collection);
        Ok(documents.delete_one(document(&filter)?).await?.deleted_count > 0)
    }
}

async fn read(mut cursor: Cursor<Value>) -> Result<Vec<Value>, Error> {
    let mut found = Vec::new();
    while cursor.advance().await? {
        found.push(cursor.deserialize_current()?);
    }
    Ok(found)
}

/// Turns a filter written as JSON into the form that the driver takes.
pub fn document(filter: &Value) -> Result<Document, Error> {
    serialize_to_document(filter).map_err(|_| Error("invalid MongoDB filter".to_owned()))
}
