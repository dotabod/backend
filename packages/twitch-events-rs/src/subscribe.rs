//! Creates subscriptions. Port of `subscribe-chat-messages-for-user.ts`.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::{log, twitch};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::event::Event;
use crate::{lock, Events};

const RENEW_TOKEN_AT_MOST_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq)]
pub(crate) enum Outcome {
    Created,
    /// It already existed, or is not wanted while the bot is banned.
    Unchanged,
}

#[derive(Debug)]
pub(crate) enum Error {
    /// The streamer removed Dotabod's access. Revoking them is the whole response, so callers
    /// should not report it as a failure.
    MissingAuthorization(String),
    RateLimited,
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingAuthorization(message) => {
                write!(formatter, "Subscription failed with status 403: {message}")
            }
            Self::RateLimited => formatter.write_str("Rate limit hit"),
            Self::Failed(reason) => formatter.write_str(reason),
        }
    }
}

impl From<twitch::Error> for Error {
    fn from(error: twitch::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

fn subscription(conduit_id: &str, event: &str, condition: &Value) -> Value {
    json!({
        "transport": { "conduit_id": conduit_id, "method": "conduit" },
        "version": "1",
        "condition": condition,
        "type": event
    })
}

impl Events {
    pub(crate) async fn subscribe(
        self: &Arc<Self>,
        conduit_id: &str,
        channel_id: &str,
        event: Event,
        mut renew_token: bool,
    ) -> Result<Outcome, Error> {
        if event == Event::CHAT && self.twitch.bot_is_banned().await {
            return Ok(Outcome::Unchanged);
        }
        let condition = match event {
            Event::USER_UPDATE => json!({ "user_id": channel_id }),
            Event::CHAT => {
                json!({ "broadcaster_user_id": channel_id, "user_id": self.twitch.bot_id() })
            }
            _ => json!({ "broadcaster_user_id": channel_id }),
        };
        let body = subscription(conduit_id, event.name(), &condition);
        loop {
            let task = self.try_to_subscribe(&body, channel_id, event, renew_token);
            if let Some(outcome) = self.limiter.run(task).await? {
                return Ok(outcome);
            }
            renew_token = true;
        }
    }

    /// `None` asks for another try with a new token. The limiter runs one task at a time, so
    /// trying again in here would hold up everything else.
    async fn try_to_subscribe(
        self: &Arc<Self>,
        body: &Value,
        channel_id: &str,
        event: Event,
        renew_token: bool,
    ) -> Result<Option<Outcome>, Error> {
        let fields = || json!({ "broadcaster_user_id": channel_id, "type": event.name() });
        // Every subscription uses the same app token, so when many fail together one new token
        // serves them all. A failed attempt to get one counts too.
        let renewed = {
            let mut renewed = lock(&self.app_token_renewed);
            let recently = renewed.is_some_and(|at| at.elapsed() < RENEW_TOKEN_AT_MOST_EVERY);
            if renew_token && !recently {
                *renewed = Some(Instant::now());
            }
            recently
        };
        if renew_token && !renewed {
            self.twitch.renew_app_token().await?;
        }

        let answer = self.twitch.create_subscription(body).await?;
        self.limiter.update(answer.limits);
        let message = answer.message();
        match answer.status {
            202 => {}
            409 => {
                let name = event.name();
                log::info(
                    &format!("Subscription already exists for {name}"),
                    json!({ "type": name }),
                );
                let mut known = self.known();
                let conflicts = known.conflicts.entry(channel_id.to_owned()).or_default();
                if !conflicts.contains(&event) {
                    conflicts.push(event);
                }
                return Ok(Some(Outcome::Unchanged));
            }
            429 => {
                log::warn(
                    "Rate limit hit, will retry automatically",
                    json!({ "type": event.name() }),
                );
                return Err(Error::RateLimited);
            }
            401 => {
                log::error(&format!("Authentication error: 401 {message}"), fields());
                if !renew_token && !renewed {
                    log::info("Retrying subscription with fresh token", fields());
                    return Ok(None);
                }
                // Twitch rejects our app token, which says nothing about the streamer, so do not
                // revoke them. Missing access of the streamer is a 403.
                return Err(Error::Failed(format!(
                    "Authentication failed after token refresh: {message}"
                )));
            }
            403 if ["authorization", "access", "permission", "scope"]
                .iter()
                .any(|term| message.contains(term)) =>
            {
                log::info(
                    &format!("Authorization issue detected, revoking user {channel_id}"),
                    json!({ "message": message, "status": 403 }),
                );
                self.revoke(channel_id);
                return Err(Error::MissingAuthorization(message));
            }
            status => {
                let mut fields = fields();
                fields["error"] = message.as_str().into();
                fields["status"] = status.into();
                log::error("Failed to subscribe", fields);
                return Err(Error::Failed(format!(
                    "Subscription failed with status {status}: {message}"
                )));
            }
        }

        #[derive(Deserialize)]
        struct Created {
            data: Vec<Subscription>,
        }
        #[derive(Deserialize)]
        struct Subscription {
            id: String,
        }
        let created: Option<Created> = serde_json::from_slice(&answer.body).ok();
        let Some(Subscription { id }) = created.and_then(|it| it.data.into_iter().next()) else {
            let reason = "Twitch returned no subscription after a successful request";
            return Err(Error::Failed(reason.to_owned()));
        };
        let mut known = self.known();
        known.subscriptions.insert(channel_id, event, &id);
        if let Some(conflicts) = known.conflicts.get_mut(channel_id) {
            conflicts.retain(|other| *other != event);
        }
        Ok(Some(Outcome::Created))
    }

    /// Gets told when anyone grants or removes access to the app. Failures are only logged.
    pub(crate) async fn subscribe_to_authorization(&self, conduit_id: &str) {
        for name in ["user.authorization.revoke", "user.authorization.grant"] {
            let condition = json!({ "client_id": self.twitch.client_id() });
            let body = subscription(conduit_id, name, &condition);
            let task = async {
                let mut answer = self.twitch.create_subscription(&body).await?;
                if answer.status == 401 {
                    log::warn(
                        &format!("Auth failed for {name}, trying with fresh token"),
                        json!({}),
                    );
                    self.twitch.renew_app_token().await?;
                    answer = self.twitch.create_subscription(&body).await?;
                }
                Ok::<_, twitch::Error>(answer)
            };
            match self.limiter.run(task).await {
                Ok(answer) if answer.status == 409 => {
                    log::info(&format!("Subscription already exists for {name}"), json!({}));
                }
                Ok(answer) if answer.status != 202 => log::error(
                    "Failed to subscribe",
                    json!({
                        "error": answer.message(), "status": answer.status, "type": name
                    }),
                ),
                Ok(_) => {}
                Err(error) => log::error(
                    &format!("Error subscribing to {name}"),
                    json!({ "error": error.to_string() }),
                ),
            }
        }
    }
}
