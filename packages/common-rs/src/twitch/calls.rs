//! The requests themselves.

use bytes::Bytes;
use jiff::Timestamp;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::request::{list, receive, retry, As, Request};
use super::{Answer, Error, Twitch};
use crate::log;

const SUBSCRIPTIONS: &str = "eventsub/subscriptions";
const PREDICTIONS: &str = "predictions";
const MANAGE_PREDICTIONS: &str = "channel:manage:predictions";

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Outcome {
    pub id: String,
    /// How many viewers picked it.
    #[serde(default)]
    pub users: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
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

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Clip {
    /// In seconds. Zero until Twitch has processed the clip.
    pub duration: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct ChatSettings {
    #[serde(rename = "emote_mode")]
    pub emote_only: bool,
    #[serde(rename = "subscriber_mode")]
    pub subscriber_only: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct User {
    pub id: String,
    pub login: String,
    pub display_name: String,
    pub created_at: Timestamp,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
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

fn first<T: serde::de::DeserializeOwned>(path: &'static str, body: &[u8]) -> Result<T, Error> {
    list(path, body)?.into_iter().next().ok_or(Error::Unreadable(path))
}

/// As the streamer, with their token.
impl Twitch {
    pub async fn create_marker(&self, user_id: &str, description: &str) -> Result<(), Error> {
        let who = As::User { id: user_id, scope: Some("channel:manage:broadcast") };
        let body = Some(json!({ "user_id": user_id, "description": description }));
        let request = Request { body, ..Request::new(Method::POST, "streams/markers") };
        self.call(who, request).await.map(drop).map_err(|error| match error {
            Error::Refused { status: 404, .. } => Error::StreamNotLive,
            other => other,
        })
    }

    /// The latest predictions, newest first. Repeated after network trouble.
    pub async fn predictions(&self, user_id: &str, limit: u8) -> Result<Vec<Prediction>, Error> {
        let who = As::User { id: user_id, scope: Some("channel:read:predictions") };
        let limit = limit.to_string();
        let query = [("broadcaster_id", user_id), ("first", limit.as_str())];
        let request = || self.call(who, Request { query: &query, ..Request::get(PREDICTIONS) });
        list(PREDICTIONS, &retry("getPredictions", request).await?)
    }

    /// `lock_after` is in seconds.
    pub async fn create_prediction(
        &self,
        user_id: &str,
        title: &str,
        outcomes: [&str; 2],
        lock_after: u32,
    ) -> Result<Prediction, Error> {
        let who = As::User { id: user_id, scope: Some(MANAGE_PREDICTIONS) };
        let body = Some(json!({
            "broadcaster_id": user_id,
            "title": title,
            "outcomes": outcomes.map(|title| json!({ "title": title })),
            "prediction_window": lock_after
        }));
        let request = Request { body, ..Request::new(Method::POST, PREDICTIONS) };
        let created = self.call(who, request).await.map_err(|error| {
            let active = error.message().contains("prediction event already active");
            if active && error.status() == Some(400) {
                Error::PredictionActive
            } else {
                error
            }
        })?;
        first(PREDICTIONS, &created)
    }

    /// Pays out the outcome. Repeated after network trouble.
    pub async fn resolve_prediction(
        &self,
        user_id: &str,
        id: &str,
        outcome_id: &str,
    ) -> Result<(), Error> {
        let end = json!({
            "broadcaster_id": user_id,
            "id": id,
            "status": "RESOLVED",
            "winning_outcome_id": outcome_id
        });
        self.end_prediction(user_id, "resolvePrediction", &end).await
    }

    /// Returns all points. Repeated after network trouble.
    pub async fn cancel_prediction(&self, user_id: &str, id: &str) -> Result<(), Error> {
        let end = json!({ "broadcaster_id": user_id, "id": id, "status": "CANCELED" });
        self.end_prediction(user_id, "cancelPrediction", &end).await
    }

    async fn end_prediction(&self, user_id: &str, label: &str, end: &Value) -> Result<(), Error> {
        let who = As::User { id: user_id, scope: Some(MANAGE_PREDICTIONS) };
        let request = || {
            let body = Some(end.clone());
            self.call(who, Request { body, ..Request::new(Method::PATCH, PREDICTIONS) })
        };
        retry(label, request).await.map(drop)
    }

    /// Returns the ID of a clip that Twitch is still processing. `duration` is in seconds.
    pub async fn create_clip(&self, user_id: &str, duration: Option<u32>) -> Result<String, Error> {
        #[derive(Deserialize)]
        struct Created {
            id: String,
        }
        let who = As::User { id: user_id, scope: Some("clips:edit") };
        let duration = duration.map(|seconds| seconds.to_string());
        let mut query = vec![("broadcaster_id", user_id)];
        query.extend(duration.as_deref().map(|seconds| ("duration", seconds)));
        let request = Request { query: &query, ..Request::new(Method::POST, "clips") };
        let created = self.call(who, request).await.map_err(|error| {
            let message = error.message().to_lowercase();
            let offline = ["channel offline", "stream not live"].map(|text| message.contains(text));
            let offline = error.status() == Some(404) && offline.contains(&true);
            if offline {
                Error::StreamNotLive
            } else {
                error
            }
        })?;
        first("clips", &created).map(|created: Created| created.id)
    }

    /// Fails only without a usable token. What Twitch did with the clips is just logged.
    pub async fn delete_clips(&self, user_id: &str, ids: &[String]) -> Result<(), Error> {
        // What the Twitch website sends, including its public client ID.
        const CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
        const HASH: &str = "df142a7eec57c5260d274b92abddb0bd1229dc538341434c90367cf1f22d71c4";
        if ids.is_empty() {
            return Ok(());
        }
        let token = self.token(As::User { id: user_id, scope: None }).await?;
        let request = self
            .http
            .post(&self.config.gql_url)
            .header("Authorization", format!("OAuth {token}"))
            .header("Client-Id", CLIENT_ID)
            .json(&json!([{
                "extensions": { "persistedQuery": { "sha256Hash": HASH, "version": 1 } },
                "operationName": "Clips_DeleteClips",
                "variables": { "input": { "slugs": ids } }
            }]));
        let mut fields = json!({ "accountId": user_id, "clipCount": ids.len() });
        let result = match receive(request).await.map_err(Error::from) {
            Ok(answer) if answer.is_success() => {
                serde_json::from_slice(&answer.body).map_err(|_| Error::Unreadable("gql"))
            }
            Ok(answer) => Err(answer.refusal()),
            Err(error) => Err(error),
        };
        let result: Value = match result {
            Ok(result) => result,
            Err(error) => {
                fields["error"] = error.to_string().into();
                fields["slugsCount"] = ids.len().into();
                log::error("Error deleting clip batch via GQL", fields);
                return Ok(());
            }
        };
        let result = &result[0];
        let deleted = result["data"]["deleteClips"]["__typename"] == "DeleteClipsPayload";
        fields[if deleted { "count" } else { "slugsCount" }] = ids.len().into();
        if let Some(error) = result["errors"][0]["message"].as_str().filter(|it| !it.is_empty()) {
            fields["error"] = error.into();
            log::error("GQL delete batch returned error", fields);
        } else if deleted {
            log::info("Successfully deleted clip batch via GQL", fields);
        } else {
            fields["response"] = result.clone();
            log::warn("GQL delete batch response format unexpected", fields);
        }
        Ok(())
    }

    /// Since when a viewer follows the channel. `None` if they do not.
    pub async fn followed_at(
        &self,
        broadcaster_id: &str,
        user_id: &str,
    ) -> Result<Option<Timestamp>, Error> {
        #[derive(Deserialize)]
        struct Follow {
            followed_at: Timestamp,
        }
        const PATH: &str = "channels/followers";
        let who = As::User { id: broadcaster_id, scope: Some("moderator:read:followers") };
        let query = [("broadcaster_id", broadcaster_id), ("user_id", user_id)];
        let body = self.call(who, Request { query: &query, ..Request::get(PATH) }).await?;
        let follows: Vec<Follow> = list(PATH, &body)?;
        Ok(follows.first().map(|follow| follow.followed_at))
    }

    pub async fn add_moderator(&self, broadcaster_id: &str, user_id: &str) -> Result<(), Error> {
        let who = As::User { id: broadcaster_id, scope: Some("channel:manage:moderators") };
        let query = [("broadcaster_id", broadcaster_id), ("user_id", user_id)];
        let request =
            Request { query: &query, ..Request::new(Method::POST, "moderation/moderators") };
        self.call(who, request).await.map(drop)
    }
}

/// As the bot, with its own token.
impl Twitch {
    fn as_bot(&self, scope: Option<&'static str>) -> As<'_> {
        As::User { id: self.bot_id(), scope }
    }

    /// Bans a viewer, or times them out for `seconds`.
    pub async fn ban(
        &self,
        broadcaster_id: &str,
        user_id: &str,
        seconds: Option<u32>,
        reason: &str,
    ) -> Result<(), Error> {
        let mut ban = json!({ "reason": reason, "user_id": user_id });
        if let Some(seconds) = seconds {
            ban["duration"] = seconds.into();
        }
        let request = Request {
            query: &[("broadcaster_id", broadcaster_id), ("moderator_id", self.bot_id())],
            body: Some(json!({ "data": ban })),
            ..Request::new(Method::POST, "moderation/bans")
        };
        self.call(self.as_bot(Some("moderator:manage:banned_users")), request).await.map(drop)
    }

    pub async fn chat_settings(&self, broadcaster_id: &str) -> Result<ChatSettings, Error> {
        const PATH: &str = "chat/settings";
        let query = [("broadcaster_id", broadcaster_id)];
        let request = Request { query: &query, ..Request::get(PATH) };
        first(PATH, &self.call(self.as_bot(None), request).await?)
    }

    pub async fn update_chat_settings(
        &self,
        broadcaster_id: &str,
        settings: ChatSettings,
    ) -> Result<(), Error> {
        let request = Request {
            query: &[("broadcaster_id", broadcaster_id), ("moderator_id", self.bot_id())],
            body: Some(json!(settings)),
            ..Request::new(Method::PATCH, "chat/settings")
        };
        self.call(self.as_bot(Some("moderator:manage:chat_settings")), request).await.map(drop)
    }

    pub async fn whisper(&self, user_id: &str, message: &str) -> Result<(), Error> {
        let request = Request {
            query: &[("from_user_id", self.bot_id()), ("to_user_id", user_id)],
            body: Some(json!({ "message": message })),
            ..Request::new(Method::POST, "whispers")
        };
        self.call(self.as_bot(Some("user:manage:whispers")), request).await.map(drop)
    }
}

/// With the app token.
impl Twitch {
    pub async fn user_by_id(&self, id: &str) -> Result<Option<User>, Error> {
        self.find("users", ("id", id)).await
    }

    pub async fn user_by_login(&self, login: &str) -> Result<Option<User>, Error> {
        self.find("users", ("login", login)).await
    }

    /// The live stream of a channel. `None` if it is offline.
    pub async fn stream(&self, user_id: &str) -> Result<Option<Stream>, Error> {
        self.find("streams", ("user_id", user_id)).await
    }

    pub async fn clip(&self, id: &str) -> Result<Option<Clip>, Error> {
        self.find("clips", ("id", id)).await
    }

    async fn find<T: serde::de::DeserializeOwned>(
        &self,
        path: &'static str,
        filter: (&str, &str),
    ) -> Result<Option<T>, Error> {
        let request = Request { query: &[filter], ..Request::get(path) };
        let body: Bytes = self.call(As::App, request).await?;
        Ok(list(path, &body)?.into_iter().next())
    }

    /// Sends a chat message once, whatever happens. The answer tells whether Twitch dropped it.
    pub async fn send_message(&self, message: ChatMessage<'_>) -> Result<Answer, Error> {
        let mut body = json!(message);
        body["sender_id"] = self.bot_id().into();
        let request = Request { body: Some(body), ..Request::new(Method::POST, "chat/messages") };
        self.once(request).await
    }

    /// One page of all EventSub subscriptions, starting after `cursor`.
    pub async fn subscriptions(&self, cursor: Option<&str>) -> Result<Answer, Error> {
        let query = cursor.map(|cursor| ("after", cursor));
        self.once(Request { query: query.as_slice(), ..Request::get(SUBSCRIPTIONS) }).await
    }

    pub async fn create_subscription(&self, subscription: &Value) -> Result<Answer, Error> {
        let body = Some(subscription.clone());
        self.once(Request { body, ..Request::new(Method::POST, SUBSCRIPTIONS) }).await
    }

    pub async fn delete_subscription(&self, id: &str) -> Result<Answer, Error> {
        let query = [("id", id)];
        self.once(Request { query: &query, ..Request::new(Method::DELETE, SUBSCRIPTIONS) }).await
    }
}
