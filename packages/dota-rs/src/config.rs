//! Where the service finds everything else. The variables are those of the Node service, plus the
//! addresses that tests and the benchmark replace.

use std::env;
use std::path::PathBuf;

use dotabod_common::twitch;

use crate::store::Timing;

/// Reads the player names and heroes from clips.
#[derive(Clone, Debug)]
pub struct Vision {
    pub url: String,
    pub key: String,
}

pub struct Config {
    /// Accepts custom games as matches and does not hold chat back.
    pub is_dev: bool,
    pub database_url: String,
    pub database_secret: String,
    pub redis_url: String,
    pub redis_timing: Timing,
    pub mongo_url: String,
    pub steam_url: String,
    pub chat_url: String,
    pub events_url: String,
    pub vision: Option<Vision>,
    /// Replaces the list of patches on dota2.com.
    pub patch_url: Option<String>,
    /// Whether Vision can also read clips from the middle of a match.
    pub reads_game_clips: bool,
    /// Holds a folder with a `translation.json` for each language.
    pub locales: PathBuf,
    pub twitch: twitch::Config,
}

impl Config {
    pub fn from_env() -> Self {
        let read = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
        let text = |name| read(name).unwrap_or_default();
        let vision_url = read("VISION_API_URL")
            .or_else(|| Some(format!("https://{}", read("VISION_API_HOST")?)))
            .map(|url| url.trim_end_matches('/').to_owned());
        Self {
            is_dev: text("DOTABOD_ENV") == "development",
            database_url: text("DB_URL"),
            database_secret: text("DB_SECRET"),
            redis_url: format!("redis://{}:6379", text("HOST_REDIS")),
            redis_timing: Timing::default(),
            mongo_url: text("MONGO_URL"),
            steam_url: format!("ws://{}:5035", text("HOST_STEAM")),
            chat_url: format!("ws://{}:5005", text("HOST_TWITCH_CHAT")),
            events_url: format!("ws://{}:5015", text("HOST_TWITCH_EVENTS")),
            vision: vision_url.map(|url| Vision { url, key: text("VISION_API_KEY") }),
            patch_url: read("DOTA_PATCH_URL"),
            reads_game_clips: text("VISION_IN_GAME_ENABLED") == "true",
            locales: PathBuf::from("locales"),
            twitch: twitch::Config::from_env(),
        }
    }
}
