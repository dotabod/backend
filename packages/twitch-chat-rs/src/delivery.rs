//! Sends one reply to Twitch. Port of `deliverChatMessage`.
//!
//! The logs tell what happened, but never what was said or why Twitch says it was dropped,
//! because that can quote it.

use dotabod_common::log;
use dotabod_common::twitch::{Answer, ChatMessage, Error};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::error::Elapsed;

use crate::replies::{Key, Reply};
use crate::{disabling, fit, Chat};

pub const SKIPPED: &str = "Twitch chat delivery skipped";

enum Outcome {
    Sent,
    /// With the code that Twitch or this service gives for it.
    Dropped(String),
}

struct Details {
    attempts: u32,
    input_length: usize,
    message_length: usize,
    stage: &'static str,
    threaded: bool,
    http_status: Option<u16>,
}

impl Details {
    fn fields(&self) -> Value {
        let mut fields = json!({
            "attempts": self.attempts,
            "input_length": self.input_length,
            "message_length": self.message_length,
            "stage": self.stage,
            "threaded": self.threaded
        });
        if let Some(status) = self.http_status {
            fields["http_status"] = status.into();
        }
        fields
    }
}

/// The error is left out, as it can quote the message.
struct Failed {
    timed_out: bool,
}

impl From<Elapsed> for Failed {
    fn from(_: Elapsed) -> Self {
        Self { timed_out: true }
    }
}

impl From<Error> for Failed {
    fn from(_: Error) -> Self {
        Self { timed_out: false }
    }
}

impl From<serde_json::Error> for Failed {
    fn from(_: serde_json::Error) -> Self {
        Self { timed_out: false }
    }
}

impl Chat {
    /// Whether viewers see it. Turns the bot off if the channel does not let it speak.
    pub(crate) async fn deliver(&self, reply: &Reply) -> bool {
        match self.in_time(self.twitch.bot_is_banned()).await {
            Ok(false) => {}
            Ok(true) => {
                log::info(SKIPPED, json!({ "reason": "bot_banned" }));
                return false;
            }
            Err(_) => {
                log::error("Twitch chat handler failed", json!({ "stage": "bot_status" }));
                return false;
            }
        }
        match self.send(reply).await {
            Outcome::Sent => true,
            Outcome::Dropped(code) => {
                if reply.may_disable && disabling::is_blocking(&code) {
                    self.disable(&reply.key.channel, &code).await;
                }
                false
            }
        }
    }

    async fn send(&self, reply: &Reply) -> Outcome {
        let mut details = Details {
            attempts: 0,
            input_length: fit::units(&reply.text),
            message_length: fit::units(&reply.key.message),
            stage: "headers",
            threaded: reply.key.parent.is_some(),
            http_status: None,
        };
        let outcome = match self.try_to_send(reply, &mut details).await {
            Ok(outcome) => outcome,
            Err(Failed { timed_out }) => {
                let how = if timed_out { "timed out" } else { "failed" };
                log::error(&format!("Twitch chat delivery {how}"), details.fields());
                return Outcome::Dropped("send_error".to_owned());
            }
        };
        match &outcome {
            Outcome::Dropped(code) if code == "user_being_disabled" => {
                let fields = json!({ "attempts": details.attempts, "reason": code });
                log::info(SKIPPED, fields);
            }
            Outcome::Dropped(code) => {
                let mut fields = details.fields();
                fields["reason"] = if is_code(code) { code } else { "unknown" }.into();
                log::warn("Twitch chat delivery rejected", fields);
            }
            Outcome::Sent if details.attempts > 1 || reply.text != reply.key.message => {
                log::info("Twitch chat delivered after fitting or retry", details.fields());
            }
            Outcome::Sent => {}
        }
        outcome
    }

    async fn try_to_send(&self, reply: &Reply, details: &mut Details) -> Result<Outcome, Failed> {
        self.in_time(self.twitch.prepare_app_token()).await??;
        let mut retry = None;
        loop {
            // Another reply can turn the bot off in the meantime.
            if self.is_disabling(&reply.key.channel) {
                return Ok(Outcome::Dropped("user_being_disabled".to_owned()));
            }
            let message = retry.as_ref().unwrap_or(&reply.key.message);
            let outcome = self.post(&reply.key, message, details).await?;
            match &outcome {
                Outcome::Dropped(code) if code == "msg_duplicate" && retry.is_none() => {
                    retry = Some(fit::fit_distinct(&reply.text));
                }
                _ => return Ok(outcome),
            }
        }
    }

    async fn post(
        &self,
        key: &Key,
        message: &str,
        details: &mut Details,
    ) -> Result<Outcome, Failed> {
        details.attempts += 1;
        details.message_length = fit::units(message);
        details.stage = "request";
        details.http_status = None;
        let message = ChatMessage {
            broadcaster_id: &key.channel,
            message,
            reply_parent_message_id: key.parent.as_deref(),
        };
        let answer = self.in_time(self.twitch.send_message(message)).await??;
        details.stage = "response";
        details.http_status = Some(answer.status);
        Ok(read(&answer)?)
    }
}

/// Fails only if the answer is no JSON.
fn read(answer: &Answer) -> serde_json::Result<Outcome> {
    #[derive(Deserialize)]
    struct Body {
        data: Vec<Delivery>,
    }
    #[derive(Deserialize)]
    struct Delivery {
        is_sent: bool,
        #[serde(default)]
        message_id: String,
        drop_reason: Option<DropReason>,
    }
    #[derive(Deserialize)]
    struct DropReason {
        code: String,
    }

    let dropped = |code: &str| Ok(Outcome::Dropped(code.to_owned()));
    match answer.status {
        200..=299 => {}
        429 => return dropped("rate_limited"),
        _ => return dropped("send_error"),
    }
    let delivery = match serde_json::from_slice::<Body>(&answer.body) {
        Ok(body) => body.data.into_iter().next(),
        Err(error) if error.is_data() => None,
        Err(error) => return Err(error),
    };
    match delivery {
        Some(it) if it.is_sent && !it.message_id.trim().is_empty() => Ok(Outcome::Sent),
        Some(Delivery { is_sent: false, drop_reason: Some(DropReason { code }), .. })
            if !code.is_empty() =>
        {
            Ok(Outcome::Dropped(code))
        }
        _ => dropped("invalid_response"),
    }
}

/// Anything else could be free text.
fn is_code(code: &str) -> bool {
    code.len() <= 64
        && code.starts_with(|first: char| first.is_ascii_lowercase())
        && code.chars().all(|it| matches!(it, 'a'..='z' | '0'..='9' | '_'))
}
