//! The requests themselves.

use bytes::Bytes;
use jiff::Timestamp;
use serde::Serialize;
use serde_json::Value;

use super::{Error, Twitch};

/// The state of a rate limit bucket. A part Twitch did not send is `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Limits {
    pub limit: Option<i64>,
    pub remaining: Option<i64>,
    /// When the bucket is full again, in Unix seconds.
    pub reset: Option<i64>,
}

/// What Twitch answered, whatever the status, for callers that handle each status themselves.
#[derive(Clone, Debug)]
pub struct Answer {
    pub status: u16,
    pub limits: Limits,
    pub body: Bytes,
}

impl Answer {
    /// Twitch's own error message, or an empty text.
    pub fn message(&self) -> String {
        todo!()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub id: String,
    /// How many viewers picked it.
    pub users: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Prediction {
    pub id: String,
    /// `ACTIVE`, `LOCKED`, `RESOLVED` or `CANCELED`.
    pub status: String,
    /// In the order they were created with.
    pub outcomes: Vec<Outcome>,
}

impl Prediction {
    /// Whether it can still be resolved or cancelled.
    pub fn is_open(&self) -> bool {
        matches!(self.status.as_str(), "ACTIVE" | "LOCKED")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    /// In seconds. Zero until Twitch has processed the clip.
    pub duration: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChatSettings {
    pub emote_only: bool,
    pub subscriber_only: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub id: String,
    pub login: String,
    pub display_name: String,
    pub created_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub started_at: Timestamp,
}

/// A chat message from the bot.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct ChatMessage<'a> {
    pub broadcaster_id: &'a str,
    pub message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_parent_message_id: Option<&'a str>,
}

/// As the streamer, with their token.
impl Twitch {
    pub async fn create_marker(&self, _user_id: &str, _description: &str) -> Result<(), Error> {
        todo!()
    }

    /// The latest predictions, newest first. Repeated after network trouble.
    pub async fn predictions(&self, _user_id: &str, _limit: u8) -> Result<Vec<Prediction>, Error> {
        todo!()
    }

    /// `lock_after` is in seconds.
    pub async fn create_prediction(
        &self,
        _user_id: &str,
        _title: &str,
        _outcomes: [&str; 2],
        _lock_after: u32,
    ) -> Result<Prediction, Error> {
        todo!()
    }

    /// Pays out the outcome. Repeated after network trouble.
    pub async fn resolve_prediction(
        &self,
        _user_id: &str,
        _id: &str,
        _outcome_id: &str,
    ) -> Result<(), Error> {
        todo!()
    }

    /// Returns all points. Repeated after network trouble.
    pub async fn cancel_prediction(&self, _user_id: &str, _id: &str) -> Result<(), Error> {
        todo!()
    }

    /// Returns the ID of a clip that Twitch is still processing. `duration` is in seconds.
    pub async fn create_clip(
        &self,
        _user_id: &str,
        _duration: Option<u32>,
    ) -> Result<String, Error> {
        todo!()
    }

    /// Fails only without a usable token. What Twitch did with the clips is just logged.
    pub async fn delete_clips(&self, _user_id: &str, _ids: &[String]) -> Result<(), Error> {
        todo!()
    }

    /// Since when a viewer follows the channel. `None` if they do not.
    pub async fn followed_at(
        &self,
        _broadcaster_id: &str,
        _user_id: &str,
    ) -> Result<Option<Timestamp>, Error> {
        todo!()
    }

    pub async fn add_moderator(&self, _broadcaster_id: &str, _user_id: &str) -> Result<(), Error> {
        todo!()
    }
}

/// As the bot, with its own token.
impl Twitch {
    /// Bans a viewer, or times them out for `seconds`.
    pub async fn ban(
        &self,
        _broadcaster_id: &str,
        _user_id: &str,
        _seconds: Option<u32>,
        _reason: &str,
    ) -> Result<(), Error> {
        todo!()
    }

    pub async fn chat_settings(&self, _broadcaster_id: &str) -> Result<ChatSettings, Error> {
        todo!()
    }

    pub async fn update_chat_settings(
        &self,
        _broadcaster_id: &str,
        _settings: ChatSettings,
    ) -> Result<(), Error> {
        todo!()
    }

    pub async fn whisper(&self, _user_id: &str, _message: &str) -> Result<(), Error> {
        todo!()
    }
}

/// With the app token.
impl Twitch {
    pub async fn user_by_id(&self, _id: &str) -> Result<Option<User>, Error> {
        todo!()
    }

    pub async fn user_by_login(&self, _login: &str) -> Result<Option<User>, Error> {
        todo!()
    }

    /// The live stream of a channel. `None` if it is offline.
    pub async fn stream(&self, _user_id: &str) -> Result<Option<Stream>, Error> {
        todo!()
    }

    pub async fn clip(&self, _id: &str) -> Result<Option<Clip>, Error> {
        todo!()
    }

    /// Sends a chat message once, whatever happens. The answer tells whether Twitch dropped it.
    pub async fn send_message(&self, _message: ChatMessage<'_>) -> Result<Answer, Error> {
        todo!()
    }

    /// One page of all EventSub subscriptions, starting after `cursor`.
    pub async fn subscriptions(&self, _cursor: Option<&str>) -> Result<Answer, Error> {
        todo!()
    }

    pub async fn create_subscription(&self, _subscription: &Value) -> Result<Answer, Error> {
        todo!()
    }

    pub async fn delete_subscription(&self, _id: &str) -> Result<Answer, Error> {
        todo!()
    }
}
