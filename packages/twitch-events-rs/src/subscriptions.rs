//! Which subscriptions exist on Twitch.

use std::collections::HashMap;

use uuid::fmt::Hyphenated;
use uuid::Uuid;

use crate::event::Event;

#[derive(Default)]
struct Channel {
    ids: Vec<(Event, Uuid)>,
    /// IDs in any other form, because Twitch does not promise one.
    others: Vec<(Event, Box<str>)>,
}

/// The ID of every subscription by the Twitch ID of the channel. There are far more of these than
/// of anything else in the service.
#[derive(Default)]
pub struct Subscriptions(HashMap<Box<str>, Channel>);

impl Subscriptions {
    /// How many channels there are.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn insert(&mut self, channel_id: &str, event: Event, id: &str) {
        if !self.0.contains_key(channel_id) {
            self.0.insert(channel_id.into(), Channel::default());
        }
        let Some(Channel { ids, others }) = self.0.get_mut(channel_id) else { return };
        ids.retain(|(other, _)| *other != event);
        others.retain(|(other, _)| *other != event);
        // Growing by one instead of doubling keeps a third of the memory free.
        if let Some(id) = compact(id) {
            ids.reserve_exact(1);
            ids.push((event, id));
        } else {
            others.reserve_exact(1);
            others.push((event, id.into()));
        }
    }

    pub fn remove(&mut self, channel_id: &str) {
        self.0.remove(channel_id);
    }

    pub fn has(&self, channel_id: &str, event: Event) -> bool {
        self.0.get(channel_id).is_some_and(|channel| {
            channel.ids.iter().any(|(other, _)| *other == event)
                || channel.others.iter().any(|(other, _)| *other == event)
        })
    }

    pub fn has_all(&self, channel_id: &str) -> bool {
        Event::REQUIRED.iter().all(|event| self.has(channel_id, *event))
    }

    /// The IDs of all subscriptions of a channel.
    pub fn ids(&self, channel_id: &str) -> Vec<String> {
        let Some(Channel { ids, others }) = self.0.get(channel_id) else { return vec![] };
        let ids = ids.iter().map(|(_, id)| id.hyphenated().to_string());
        ids.chain(others.iter().map(|(_, id)| id.to_string())).collect()
    }
}

/// `None` if the text could not be restored exactly.
fn compact(id: &str) -> Option<Uuid> {
    let uuid = Uuid::try_parse(id).ok()?;
    (*uuid.hyphenated().encode_lower(&mut [0; Hyphenated::LENGTH]) == *id).then_some(uuid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_every_id_exactly() {
        let ids = [
            "01234567-89ab-cdef-0123-456789abcdef",
            "01234567-89AB-cdef-0123-456789abcdef",
            "0123456789abcdef0123456789abcdef",
            "s1",
            "",
        ];
        for id in ids {
            let mut subscriptions = Subscriptions::default();
            subscriptions.insert("1", Event::ONLINE, id);
            assert_eq!(subscriptions.ids("1"), [id]);
        }
        assert_eq!(size_of::<(Event, Uuid)>(), 17);
    }

    #[test]
    fn a_later_id_replaces_an_earlier_one() {
        let uuid = "01234567-89ab-cdef-0123-456789abcdef";
        let mut subscriptions = Subscriptions::default();
        subscriptions.insert("1", Event::ONLINE, "first");
        subscriptions.insert("1", Event::OFFLINE, "offline");
        subscriptions.insert("1", Event::ONLINE, uuid);
        assert_eq!(subscriptions.ids("1"), [uuid, "offline"]);
        subscriptions.insert("1", Event::ONLINE, "last");
        assert_eq!(subscriptions.ids("1"), ["offline", "last"]);
        assert!(subscriptions.has("1", Event::ONLINE));
        assert!(!subscriptions.has("1", Event::CHAT) && !subscriptions.has("2", Event::ONLINE));

        subscriptions.remove("1");
        assert!(subscriptions.is_empty());
    }
}
