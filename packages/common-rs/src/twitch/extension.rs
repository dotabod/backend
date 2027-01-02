//! Messages to the Twitch extension that shows item tooltips.

use aws_lc_rs::hmac;
use base64::prelude::{Engine, BASE64_STANDARD_NO_PAD, BASE64_URL_SAFE_NO_PAD};
use jiff::Timestamp;
use serde_json::json;

use super::request::receive;
use super::{Error, Twitch};

const VALID_FOR_SECONDS: i64 = 60;

impl Twitch {
    /// Sends a message to everyone who has the extension open on this channel.
    pub async fn broadcast(&self, broadcaster_id: &str, message: &str) -> Result<(), Error> {
        let expires = Timestamp::now().as_second() + VALID_FOR_SECONDS;
        let token = sign(&self.config.extension_secret, broadcaster_id, self.bot_id(), expires);
        let request = self
            .http
            .post(format!("{}/extensions/pubsub", self.config.api_url))
            .header("Client-Id", &self.config.extension_client_id)
            .bearer_auth(token)
            .json(&json!({
                "target": ["broadcast"],
                "broadcaster_id": broadcaster_id,
                "message": message
            }));
        let answer = receive(request).await?;
        if answer.is_success() {
            Ok(())
        } else {
            Err(answer.refusal())
        }
    }
}

/// The signed JWT that the extension API takes instead of an access token.
fn sign(secret: &str, broadcaster_id: &str, owner_id: &str, expires: i64) -> String {
    // Either base64 alphabet, with or without padding. A broken secret gives a token that Twitch
    // rejects.
    let secret: String = secret
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '=')
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    let secret = BASE64_STANDARD_NO_PAD.decode(secret).unwrap_or_default();
    let header = BASE64_URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256"}"#);
    let claims = json!({
        "channel_id": broadcaster_id,
        "pubsub_perms": { "send": ["broadcast"] },
        "exp": expires,
        "user_id": owner_id,
        "role": "external"
    });
    let content = format!("{header}.{}", BASE64_URL_SAFE_NO_PAD.encode(claims.to_string()));
    let signature = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &secret), content.as_bytes());
    format!("{content}.{}", BASE64_URL_SAFE_NO_PAD.encode(signature))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The expected token was signed with Node's own HMAC, see `data/extension-token.json`.
    #[test]
    fn signs_like_node() {
        let case: serde_json::Value =
            serde_json::from_str(include_str!("../../data/extension-token.json")).unwrap();
        let text = |key: &str| case[key].as_str().unwrap();
        for secret in [text("secret"), text("urlSafeSecret")] {
            let token = sign(secret, "40754777", "843245458", 1_798_623_626);
            assert_eq!(token, text("token"));
        }
    }
}
