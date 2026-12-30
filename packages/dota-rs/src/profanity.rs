//! Decides which text may be shown. Port of `packages/profanity-filter`.

use std::env;
use std::time::Duration;

use dotabod_common::log;
use reqwest::Client;
use serde_json::{json, Value};

use crate::commands::song;

/// What flagged text is replaced with.
pub const REDACTED: &str = "***";
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    /// Blank, very short or known to be harmless, so nobody else is asked.
    Safe,
    Flagged,
    /// Passed all word lists. OpenAI decides if there is a key.
    Unknown,
}

pub struct Moderator {
    http: Client,
    url: String,
    key: String,
}

impl Moderator {
    /// An empty `key` leaves the decision to the word lists.
    pub fn new(http: Client, url: &str, key: &str) -> Self {
        Self { http, url: url.trim_end_matches('/').to_owned(), key: key.to_owned() }
    }

    /// Reads `OPENAI_API_KEY` and `OPENAI_URL`.
    pub fn from_env(http: Client) -> Self {
        let read = |name| env::var(name).ok().filter(|value: &String| !value.is_empty());
        let url = read("OPENAI_URL");
        let url = url.as_deref().unwrap_or("https://api.openai.com/v1");
        Self::new(http, url, &read("OPENAI_API_KEY").unwrap_or_default())
    }

    /// Returns the text itself, or `REDACTED`. Only blank text gives a blank result.
    pub async fn moderate(&self, text: &str) -> String {
        let flagged = match check(text) {
            Verdict::Safe => false,
            Verdict::Flagged => true,
            Verdict::Unknown if self.key.is_empty() => false,
            Verdict::Unknown => self.ask(text).await.unwrap_or_else(|error| {
                let error = error.without_url().to_string();
                log::error("Error using OpenAI moderation API", json!({ "error": error }));
                false
            }),
        };
        if flagged { REDACTED } else { text }.to_owned()
    }

    async fn ask(&self, text: &str) -> Result<bool, reqwest::Error> {
        let request = self
            .http
            .post(format!("{}/moderations", self.url))
            .bearer_auth(&self.key)
            .timeout(TIMEOUT)
            .json(&json!({ "input": text, "model": "omni-moderation-latest" }));
        let answer: Value = request.send().await?.error_for_status()?.json().await?;
        Ok(answer["results"][0]["flagged"] == true)
    }
}

impl song::Moderator for Moderator {
    async fn moderate(&self, text: &str) -> Option<String> {
        let text = self.moderate(text).await;
        (!text.is_empty()).then_some(text)
    }
}

/// What the word lists say about a text.
pub fn check(text: &str) -> Verdict {
    todo!("check {text}")
}
