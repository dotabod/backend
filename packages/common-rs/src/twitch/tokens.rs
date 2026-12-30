//! The app token, the tokens of streamers and whether the bot is banned.

use super::{Error, Twitch};

impl Twitch {
    /// Makes sure an app token is ready. Requests fetch it by themselves, so this is only for
    /// callers that want to tell a failed token apart from a failed request.
    pub async fn prepare_app_token(&self) -> Result<(), Error> {
        todo!()
    }

    /// Replaces the app token, for callers that see a status 401 in an `Answer`. All other
    /// requests do this by themselves.
    pub async fn renew_app_token(&self) -> Result<(), Error> {
        todo!()
    }

    /// Loads the user's tokens from the database again, such as after a new sign-in. Keeps the
    /// ones in memory if that fails. Also ends `Error::SignInRequired`.
    pub async fn reload(&self, _user_id: &str) -> Result<(), Error> {
        todo!()
    }

    /// Drops the user's tokens from memory. The next request loads them again.
    pub fn forget(&self, _user_id: &str) {
        todo!()
    }

    /// Whether the bot's own account can be used. Asks the database at most once a minute and
    /// counts no answer as banned.
    pub async fn bot_is_banned(&self) -> bool {
        todo!()
    }

    /// Overrides the answer of `bot_is_banned` until the next look at the database.
    pub fn set_bot_banned(&self, _banned: bool) {
        todo!()
    }
}
