//! The types of Twitch events that belong to a channel.

/// An index into `NAMES`, because there is one for each of the 146,000 subscriptions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event(u8);

impl Event {
    pub const CHAT: Self = Self(0);
    pub const OFFLINE: Self = Self(1);
    pub const ONLINE: Self = Self(2);
    pub const USER_UPDATE: Self = Self(3);

    /// What every streamer needs, most important first.
    pub const REQUIRED: [Self; 11] = [
        Self::CHAT,
        Self::OFFLINE,
        Self::ONLINE,
        Self::USER_UPDATE,
        Self(4),
        Self(5),
        Self(6),
        Self(7),
        Self(8),
        Self(9),
        Self(10),
    ];

    /// `None` for types that Twitch added later, and for those about the app itself.
    pub fn named(name: &str) -> Option<Self> {
        NAMES.iter().position(|known| *known == name)?.try_into().ok().map(Self)
    }

    pub fn name(self) -> &'static str {
        NAMES[usize::from(self.0)]
    }

    /// Without these the bot does not work for the streamer. The others only add predictions and
    /// polls to the overlay.
    pub fn is_critical(self) -> bool {
        self.0 <= Self::USER_UPDATE.0
    }
}

const NAMES: [&str; 75] = [
    "channel.chat.message",
    "stream.offline",
    "stream.online",
    "user.update",
    "channel.prediction.begin",
    "channel.prediction.progress",
    "channel.prediction.lock",
    "channel.prediction.end",
    "channel.poll.begin",
    "channel.poll.progress",
    "channel.poll.end",
    "automod.message.hold",
    "automod.message.update",
    "automod.settings.update",
    "automod.terms.update",
    "channel.ad_break.begin",
    "channel.ban",
    "channel.channel_points_automatic_reward_redemption.add",
    "channel.channel_points_custom_reward.add",
    "channel.channel_points_custom_reward.remove",
    "channel.channel_points_custom_reward.update",
    "channel.channel_points_custom_reward_redemption.add",
    "channel.channel_points_custom_reward_redemption.update",
    "channel.charity_campaign.donate",
    "channel.charity_campaign.progress",
    "channel.charity_campaign.start",
    "channel.charity_campaign.stop",
    "channel.chat.clear",
    "channel.chat.clear_user_messages",
    "channel.chat.message_delete",
    "channel.chat.notification",
    "channel.chat.user_message_hold",
    "channel.chat.user_message_update",
    "channel.chat_settings.update",
    "channel.cheer",
    "channel.follow",
    "channel.goal.begin",
    "channel.goal.end",
    "channel.goal.progress",
    "channel.guest_star_guest.update",
    "channel.guest_star_session.begin",
    "channel.guest_star_session.end",
    "channel.guest_star_settings.update",
    "channel.hype_train.begin",
    "channel.hype_train.end",
    "channel.hype_train.progress",
    "channel.moderate",
    "channel.moderator.add",
    "channel.moderator.remove",
    "channel.raid",
    "channel.shared_chat.begin",
    "channel.shared_chat.end",
    "channel.shared_chat.update",
    "channel.shield_mode.begin",
    "channel.shield_mode.end",
    "channel.shoutout.create",
    "channel.shoutout.receive",
    "channel.subscribe",
    "channel.subscription.end",
    "channel.subscription.gift",
    "channel.subscription.message",
    "channel.suspicious_user.message",
    "channel.suspicious_user.update",
    "channel.unban",
    "channel.unban_request.create",
    "channel.unban_request.resolve",
    "channel.update",
    "channel.vip.add",
    "channel.vip.remove",
    "channel.warning.acknowledge",
    "channel.warning.send",
    "conduit.shard.disabled",
    "drop.entitlement.grant",
    "extension.bits_transaction.create",
    "user.whisper.message",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_indexes_agree() {
        for name in NAMES {
            assert_eq!(Event::named(name).unwrap().name(), name);
        }
        assert_eq!(Event::ONLINE.name(), "stream.online");
        assert_eq!(Event::REQUIRED[10].name(), "channel.poll.end");
        let critical: Vec<_> = Event::REQUIRED.into_iter().filter(|it| it.is_critical()).collect();
        assert_eq!(critical, [Event::CHAT, Event::OFFLINE, Event::ONLINE, Event::USER_UPDATE]);
        for name in ["channel.future.event", "user.authorization.grant"] {
            assert_eq!(Event::named(name), None);
        }
    }
}
