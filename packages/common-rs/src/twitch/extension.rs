//! Messages to the Twitch extension that shows item tooltips.

use super::{Error, Twitch};

impl Twitch {
    /// Sends a message to everyone who has the extension open on this channel.
    pub async fn broadcast(&self, _broadcaster_id: &str, _message: &str) -> Result<(), Error> {
        todo!()
    }
}
