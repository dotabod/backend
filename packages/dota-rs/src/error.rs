//! Why something in the background failed. Safe to log: none of the parts hold tokens.

use std::fmt;

use dotabod_common::{database, mongo, twitch};
use redis::RedisError;

#[derive(Debug)]
pub enum Error {
    Database(database::Error),
    Mongo(mongo::Error),
    Redis(RedisError),
    Twitch(twitch::Error),
}

impl Error {
    /// Whether Redis just started and still reads its data.
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Redis(error) if error.code() == Some("LOADING"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => error.fmt(formatter),
            Self::Mongo(error) => error.fmt(formatter),
            Self::Redis(error) => error.fmt(formatter),
            Self::Twitch(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for Error {}

impl From<database::Error> for Error {
    fn from(error: database::Error) -> Self {
        Self::Database(error)
    }
}

impl From<mongo::Error> for Error {
    fn from(error: mongo::Error) -> Self {
        Self::Mongo(error)
    }
}

impl From<RedisError> for Error {
    fn from(error: RedisError) -> Self {
        Self::Redis(error)
    }
}

impl From<twitch::Error> for Error {
    fn from(error: twitch::Error) -> Self {
        Self::Twitch(error)
    }
}
