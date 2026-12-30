//! A streamer's account, and when the bot may write in their chat. Port of `say.ts`.

use std::time::Duration;

use jiff::Timestamp;
use serde_json::Value;

use crate::settings::{Settings, Subscription};

/// Keeps chat behind what viewers see. Not used in development.
const GLOBAL_DELAY: Duration = Duration::from_secs(7);
const HIGH_MMR: f64 = 8500.0;

#[derive(Clone, Debug)]
pub struct SteamAccount {
    pub steam_id: u32,
    pub mmr: f64,
    pub leaderboard_rank: Option<u32>,
    /// Whether the account's name is known. `!mmr` has no answer without it.
    pub has_name: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Streamer {
    pub token: String,
    pub twitch_id: String,
    pub name: String,
    pub locale: String,
    /// Whether the bot may write in the channel. Streamers who signed up long ago have to sign in
    /// again first.
    pub can_chat: bool,
    pub beta_tester: bool,
    pub stream_started: Option<Timestamp>,
    pub mmr: f64,
    pub steam_id: Option<u32>,
    pub accounts: Vec<SteamAccount>,
    pub settings: Settings,
    pub subscription: Option<Subscription>,
}

/// What has to be on for a message to be sent, besides chat messages in general.
#[derive(Clone, Copy, Debug)]
pub enum Gate<'a> {
    None,
    Setting(&'a str),
    Chatter(&'a str),
}

impl Streamer {
    pub fn is_on(&self, setting: &str) -> bool {
        self.settings.is_on(setting, self.subscription.as_ref())
    }

    pub fn may_say(&self, gate: Gate<'_>) -> bool {
        if self.is_on("commandDisable") || !self.is_on("chatter") {
            return false;
        }
        match gate {
            Gate::None => true,
            Gate::Setting(setting) => self.is_on(setting),
            Gate::Chatter(chatter) => {
                self.settings.chatter_is_on(chatter, self.subscription.as_ref())
            }
        }
    }

    pub fn chat_delay(&self, is_dev: bool) -> Duration {
        let setting = self.settings.get("streamDelay", self.subscription.as_ref());
        let millis = setting.as_f64().unwrap_or_default().max(0.0);
        let global = if is_dev { Duration::ZERO } else { GLOBAL_DELAY };
        Duration::from_millis(millis as u64) + global
    }

    /// Valve hides live rosters at this level, so other sources are used.
    pub fn is_high_mmr(&self) -> bool {
        let current = self.accounts.iter().find(|account| Some(account.steam_id) == self.steam_id);
        self.mmr > HIGH_MMR
            || current.is_some_and(|account| {
                account.mmr >= HIGH_MMR || account.leaderboard_rank.is_some_and(|rank| rank != 0)
            })
    }

    pub fn update_setting(&mut self, key: &str, value: Value) {
        self.settings.set(key, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pro() -> Streamer {
        Streamer {
            subscription: Some(Subscription {
                id: "s1".to_owned(),
                is_gift: false,
                status: "ACTIVE".to_owned(),
                tier: "PRO".to_owned(),
            }),
            ..Streamer::default()
        }
    }

    #[test]
    fn stays_silent_when_disabled_or_muted() {
        let mut streamer = pro();
        assert!(streamer.may_say(Gate::None));
        streamer.update_setting("chatter", json!(false));
        assert!(!streamer.may_say(Gate::None));
        streamer.update_setting("chatter", json!(true));
        streamer.update_setting("commandDisable", json!(true));
        assert!(!streamer.may_say(Gate::None));
    }

    #[test]
    fn checks_the_message_kind() {
        let mut streamer = pro();
        assert!(streamer.may_say(Gate::Setting("tellChatBets")));
        assert!(streamer.may_say(Gate::Chatter("roshPickup")));
        streamer.subscription = None;
        assert!(!streamer.may_say(Gate::Setting("tellChatBets")));
        assert!(!streamer.may_say(Gate::Chatter("roshPickup")));
        assert!(streamer.may_say(Gate::Chatter("tip")));
    }

    #[test]
    fn adds_the_stream_delay_to_the_global_one() {
        let mut streamer = pro();
        assert_eq!(streamer.chat_delay(false), GLOBAL_DELAY);
        streamer.update_setting("streamDelay", json!(5000));
        assert_eq!(streamer.chat_delay(false), Duration::from_secs(12));
        assert_eq!(streamer.chat_delay(true), Duration::from_secs(5));
    }

    #[test]
    fn recognises_high_mmr_by_rating_or_leaderboard() {
        let account = |mmr, leaderboard_rank| SteamAccount {
            steam_id: 1,
            mmr,
            leaderboard_rank,
            has_name: true,
        };
        let with = |mmr, account| Streamer {
            mmr,
            steam_id: Some(1),
            accounts: vec![account],
            ..Streamer::default()
        };
        assert!(!with(8500.0, account(8499.0, Some(0))).is_high_mmr());
        assert!(with(8501.0, account(0.0, None)).is_high_mmr());
        assert!(with(0.0, account(8500.0, None)).is_high_mmr());
        assert!(with(0.0, account(0.0, Some(4000))).is_high_mmr());
        let other = Streamer { steam_id: Some(2), ..with(0.0, account(9000.0, Some(1))) };
        assert!(!other.is_high_mmr());
    }
}
