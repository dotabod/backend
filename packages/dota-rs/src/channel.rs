//! The streamers in memory: their account, their packets and what their match is up to.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;

use tokio::time::Instant;

use crate::accounts::{Loaded, Who};
use crate::game::Game;
use crate::packet::{get, get_str, is_playing_match, Object};
use crate::session::Session;
use crate::streamer::Streamer;

/// One streamer. Read it with `view` and change it with `update`.
pub struct Channel {
    /// The user ID, which is also the token in the streamer's Dota and overlay setup.
    pub token: Arc<str>,
    state: Mutex<State>,
}

/// Everything about a streamer that changes.
pub struct State {
    streamer: Arc<Streamer>,
    pub session: Session,
    /// Set while the stream is offline or the bot is turned off. Packets are then ignored.
    pub disabled: bool,
    pub(crate) game: Game,
}

/// One streamer's state at one moment. Cheap to take, because the account and packet are shared.
#[derive(Clone)]
pub struct View {
    pub streamer: Arc<Streamer>,
    /// The latest packet of a live stream, however old. See `App::is_fresh`.
    pub packet: Option<Arc<Object>>,
    pub received: Option<Instant>,
    pub online: bool,
    pub disabled: bool,
    /// Whether the Steam account that is playing belongs to another user.
    pub multi_account: bool,
}

impl View {
    /// Part of the latest packet.
    pub fn get(&self, path: &[&str]) -> Option<&Value> {
        get(self.packet.as_ref()?, path)
    }

    /// Like `get`, for texts that are not empty.
    pub fn text(&self, path: &[&str]) -> Option<&str> {
        get_str(self.packet.as_ref()?, path).filter(|text| !text.is_empty())
    }

    /// The match ID in the latest packet. "0" in menus and custom games.
    pub fn match_id(&self) -> Option<&str> {
        self.text(&["map", "matchid"])
    }

    pub fn hero_id(&self) -> Option<u32> {
        let id = self.get(&["hero", "id"])?.as_u64()?;
        u32::try_from(id).ok().filter(|id| *id != 0)
    }

    pub fn is_playing(&self, is_dev: bool) -> bool {
        self.packet.as_ref().is_some_and(|packet| is_playing_match(packet, true, is_dev))
    }
}

impl Channel {
    pub(crate) fn new(Loaded { streamer, online }: Loaded) -> Self {
        let disabled = !online || streamer.is_on("commandDisable");
        Self {
            token: streamer.token.as_str().into(),
            state: Mutex::new(State {
                streamer: Arc::new(streamer),
                session: Session::new(online),
                disabled,
                game: Game::default(),
            }),
        }
    }

    pub fn view(&self) -> View {
        self.state().view()
    }

    /// The name of something in Redis that belongs to the streamer.
    pub fn key(&self, name: &str) -> String {
        format!("{}:{name}", self.token)
    }

    /// Changes the state while nothing else can see it. Keep it short, and do not call other
    /// methods of this channel inside.
    pub fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut self.state())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    pub fn streamer(&self) -> &Streamer {
        &self.streamer
    }

    /// Views taken earlier keep the old values.
    pub fn streamer_mut(&mut self) -> &mut Streamer {
        Arc::make_mut(&mut self.streamer)
    }

    /// Does nothing if the stream was already like that, so a bot that was turned off stays off.
    pub fn set_online(&mut self, online: bool, now: Instant) {
        if self.session.is_online() == online {
            return;
        }
        self.session.set_online(online, now);
        self.disabled = !online;
    }

    /// How many game events of this match are remembered.
    pub fn seen_events(&self) -> usize {
        self.game.seen_events.len()
    }

    pub(crate) fn view(&self) -> View {
        View {
            streamer: Arc::clone(&self.streamer),
            packet: self.session.current().cloned(),
            received: self.session.received_at(),
            online: self.session.is_online(),
            disabled: self.disabled,
            multi_account: self.game.multi_account.is_some(),
        }
    }
}

#[derive(Default)]
struct Maps {
    by_token: HashMap<Arc<str>, Arc<Channel>>,
    by_twitch_id: HashMap<String, Arc<Channel>>,
}

/// The streamers that sent a packet, a chat message or opened an overlay since the start.
#[derive(Default)]
pub struct Channels(Mutex<Maps>);

impl Channels {
    pub fn get(&self, who: Who<'_>) -> Option<Arc<Channel>> {
        let maps = self.maps();
        match who {
            Who::Token(token) => maps.by_token.get(token),
            Who::TwitchId(id) => maps.by_twitch_id.get(id),
        }
        .cloned()
    }

    /// Looks at every streamer, so prefer `get`. Accepts `#Name`.
    pub fn by_name(&self, name: &str) -> Option<Arc<Channel>> {
        let name = name.trim_start_matches('#').to_lowercase();
        let has_name = |channel: &Arc<Channel>| channel.view().streamer.name.to_lowercase() == name;
        self.all().into_iter().find(has_name)
    }

    pub fn all(&self) -> Vec<Arc<Channel>> {
        self.maps().by_token.values().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.maps().by_token.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the new channel, or `Err` with the one that is already there.
    pub(crate) fn add(&self, loaded: Loaded) -> Result<Arc<Channel>, Arc<Channel>> {
        let mut maps = self.maps();
        if let Some(existing) = maps.by_token.get(loaded.streamer.token.as_str()) {
            return Err(Arc::clone(existing));
        }
        let twitch_id = loaded.streamer.twitch_id.clone();
        let channel = Arc::new(Channel::new(loaded));
        maps.by_token.insert(Arc::clone(&channel.token), Arc::clone(&channel));
        maps.by_twitch_id.insert(twitch_id, Arc::clone(&channel));
        Ok(channel)
    }

    pub(crate) fn remove(&self, token: &str) {
        let mut maps = self.maps();
        maps.by_token.remove(token);
        maps.by_twitch_id.retain(|_, channel| &*channel.token != token);
    }

    fn maps(&self) -> MutexGuard<'_, Maps> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(token: &str, twitch_id: &str, name: &str) -> Loaded {
        let streamer = Streamer {
            token: token.to_owned(),
            twitch_id: twitch_id.to_owned(),
            name: name.to_owned(),
            ..Streamer::default()
        };
        Loaded { streamer, online: true }
    }

    #[test]
    fn finds_a_streamer_by_every_name() {
        let channels = Channels::default();
        let added = channels.add(loaded("a", "7", "Lina")).ok().unwrap();
        assert!(channels.add(loaded("a", "7", "Lina")).is_err());
        for found in [
            channels.get(Who::Token("a")),
            channels.get(Who::TwitchId("7")),
            channels.by_name("#lina"),
        ] {
            assert!(Arc::ptr_eq(&found.unwrap(), &added));
        }
        channels.remove("a");
        assert!(channels.is_empty() && channels.get(Who::TwitchId("7")).is_none());
    }

    #[test]
    fn stays_off_until_the_next_stream() {
        let channel = Channel::new(loaded("a", "7", "Lina"));
        let set_online = |online| {
            channel.update(|state| state.set_online(online, Instant::now()));
            channel.view().disabled
        };
        channel.update(|state| state.disabled = true);
        assert!(set_online(true));
        assert!(set_online(false));
        assert!(!set_online(true));
    }

    #[test]
    fn keeps_a_view_as_it_was() {
        let channel = Channel::new(loaded("a", "7", "Lina"));
        let before = channel.view();
        channel.update(|state| state.streamer_mut().mmr = 5000.0);
        assert_eq!((before.streamer.mmr, channel.view().streamer.mmr), (0.0, 5000.0));
    }
}
