//! Everything the services ask of Twitch.
//!
//! Tokens of streamers come from the `accounts` table on first use, stay in memory and are
//! refreshed when needed, so callers only name the user. A request is repeated only where the
//! Node services repeat it.

mod calls;
mod conduit;
mod error;
mod extension;
mod request;
mod tokens;

use std::env;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT};
use reqwest::Client;

use crate::database::Database;

pub use calls::{ChatMessage, ChatSettings, Clip, Outcome, Prediction, Stream, User};
pub use error::Error;
pub use request::{Answer, Limits};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Config {
    pub client_id: String,
    pub client_secret: String,
    /// The Twitch ID of the bot.
    pub bot_id: String,
    /// Used instead of looking up the conduit.
    pub conduit_id: Option<String>,
    pub extension_client_id: String,
    /// Base64, as the Twitch developer console shows it.
    pub extension_secret: String,
    pub api_url: String,
    pub auth_url: String,
    /// The API of the Twitch website, which is the only one that can delete clips.
    pub gql_url: String,
}

impl Config {
    /// Reads the same variables as the Node services. A missing one is left empty, and requests
    /// that need it then fail.
    pub fn from_env() -> Self {
        let read = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
        let text = |name| read(name).unwrap_or_default();
        let address = |name, default: &str| {
            read(name).unwrap_or_else(|| default.to_owned()).trim_end_matches('/').to_owned()
        };
        Self {
            client_id: text("TWITCH_CLIENT_ID"),
            client_secret: text("TWITCH_CLIENT_SECRET"),
            bot_id: text("TWITCH_BOT_PROVIDERID"),
            conduit_id: read("TWITCH_CONDUIT_ID"),
            extension_client_id: text("TWITCH_EXT_CLIENT_ID"),
            extension_secret: text("TWITCH_EXT_SECRET"),
            api_url: address("TWITCH_API_URL", "https://api.twitch.tv/helix"),
            auth_url: address("TWITCH_AUTH_URL", "https://id.twitch.tv/oauth2"),
            gql_url: address("TWITCH_GQL_URL", "https://gql.twitch.tv/gql"),
        }
    }
}

pub struct Twitch {
    config: Config,
    database: Arc<Database>,
    http: Client,
    conduit: conduit::Cache,
    tokens: tokens::Tokens,
}

impl Twitch {
    pub fn new(config: Config, database: Arc<Database>) -> Result<Self, reqwest::Error> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let http = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .default_headers(headers)
            .timeout(TIMEOUT)
            .build()?;
        Ok(Self {
            config,
            database,
            http,
            conduit: conduit::Cache::default(),
            tokens: tokens::Tokens::default(),
        })
    }

    pub fn client_id(&self) -> &str {
        &self.config.client_id
    }

    pub fn bot_id(&self) -> &str {
        &self.config.bot_id
    }
}
