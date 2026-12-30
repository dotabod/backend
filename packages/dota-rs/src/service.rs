//! Connects HTTP, overlays, database changes and match checks to the streamers in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dotabod_common::i18n::I18n;
use dotabod_common::log;
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::accounts::{may_chat, Who};
use crate::app::App;
use crate::channel::Channel;
use crate::error::Error;
use crate::http::{Reply, Site};
use crate::mmr::MmrChange;
use crate::overlay_socket::{self, Client, Window};
use crate::packet::{get, get_str, Object};
use crate::record::{Options, PARTY_MMR, RANKED, SOLO_MMR};
use crate::streamer::Streamer;
use crate::verification::{self, Match};
use crate::watcher::{self, Profile};

/// The database can report one change twice.
const TOGGLE_ONCE_PER: Duration = Duration::from_secs(5);

pub struct Service {
    app: Arc<App>,
    /// When the bot was last turned on or off for a user, and which of the two.
    toggled: Mutex<HashMap<String, (Instant, bool)>>,
}

impl Service {
    pub fn new(app: Arc<App>) -> Arc<Self> {
        Arc::new(Self { app, toggled: Mutex::default() })
    }

    fn channel(&self, token: &str) -> Option<Arc<Channel>> {
        self.app.channels.get(Who::Token(token))
    }

    fn is_repeated(&self, token: &str, disabled: bool) -> bool {
        let mut toggled = self.toggled.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        toggled.retain(|_, (at, _)| now - *at < TOGGLE_ONCE_PER);
        if toggled.get(token).is_some_and(|(_, last)| *last == disabled) {
            return true;
        }
        toggled.insert(token.to_owned(), (now, disabled));
        false
    }
}

impl Site for Service {
    async fn packet(&self, packet: Object) -> Reply {
        self.app.receive(packet).await
    }

    async fn twitch_id(&self, token: &str) -> Option<String> {
        let user = format!("eq.{token}");
        let query = [("select", "providerAccountId"), ("userId", user.as_str())];
        let accounts = self.app.database.select("accounts", &query).await.ok()?;
        Some(accounts.first()?["providerAccountId"].as_str()?.to_owned())
    }

    fn resubscribe(&self, twitch_id: &str) {
        self.app.events.emit("resubscribe", [json!(twitch_id)]);
    }

    async fn tooltips(&self, twitch_id: &str) -> Result<Option<Value>, Error> {
        let Some(channel) = self.app.find(Who::TwitchId(twitch_id)).await else {
            return Ok(None);
        };
        let view = channel.view();
        let is_current = view.online && self.app.is_fresh(&view);
        let Some(packet) = view.packet.as_ref().filter(|_| is_current) else {
            return Ok(None);
        };
        let roster = self.app.roster(&view).await?;
        let heroes: Vec<_> = roster.players.iter().map(|player| player.hero_id).collect();
        Ok(Some(tooltips(packet, &heroes)))
    }
}

/// Leaves out what the packet does not have, like `JSON.stringify`.
fn tooltips(packet: &Object, heroes: &[Option<u32>]) -> Value {
    let names = |group: &str, slot: &str, count: usize| -> Vec<Value> {
        let read = |index| {
            let item = get(packet, &[group, &format!("{slot}{index}")])?;
            Some(item.get("name").cloned().unwrap_or_default())
        };
        (0..count).filter_map(read).collect()
    };
    let mut answer = json!({
        "abilities": names("abilities", "ability", 20),
        "heroes": heroes,
        "items": names("items", "slot", 9)
    });
    if let Some(hero) = get(packet, &["hero", "id"]) {
        answer["hero"] = hero.clone();
    }
    if let Some(neutral) = get_str(packet, &["items", "neutral0", "name"]) {
        answer["neutral"] = neutral.into();
    }
    answer
}

impl overlay_socket::Service for Service {
    async fn find(&self, who: Who<'_>) -> Option<Client> {
        let streamer = self.app.find(who).await?.view().streamer;
        Some(Client { token: streamer.token.clone(), twitch_id: streamer.twitch_id.clone() })
    }

    fn overlay_seen(&self, token: &str) {
        self.app.signals.overlay_seen(token);
    }

    async fn overlay_connected(&self, token: &str) {
        self.app.overlay_connected(token).await;
    }

    async fn win_loss(&self, token: &str, window: Window) -> Option<Value> {
        let view = self.app.find(Who::Token(token)).await?.view();
        let options = Options { window, ..Options::default() };
        let record = self.app.record(&view.streamer, &options).await;
        Some(json!({
            "records": record.lines, "statsDays": record.days, "statsDaysTotal": record.days_total
        }))
    }
}

impl watcher::Streamers for Service {
    fn edit<T>(&self, token: &str, edit: impl FnOnce(&mut Streamer) -> T) -> Option<T> {
        Some(self.channel(token)?.update(|state| edit(state.streamer_mut())))
    }

    fn is_online(&self, token: &str) -> bool {
        self.channel(token).is_some_and(|channel| channel.view().online)
    }

    fn set_online(&self, token: &str, online: bool) {
        if let Some(channel) = self.channel(token) {
            channel.update(|state| state.set_online(online, std::time::Instant::now()));
        }
    }

    fn set_profile(&self, token: &str, profile: Profile<'_>) {
        self.edit(token, |streamer| {
            profile.name.clone_into(&mut streamer.name);
            profile.locale.clone_into(&mut streamer.locale);
            streamer.beta_tester = profile.beta_tester;
            streamer.stream_started = profile.stream_started;
        });
    }

    fn set_scope(&self, token: &str, scope: &str) {
        self.edit(token, |streamer| streamer.can_chat = may_chat(&json!(scope)));
    }

    async fn forget(&self, token: &str) {
        if let Some(channel) = self.channel(token) {
            self.app.forget(&channel).await;
        }
    }

    async fn reload_tokens(&self, twitch_id: &str) {
        if let Err(error) = self.app.twitch.reload(twitch_id).await {
            let fields = json!({ "error": error.to_string(), "twitchId": twitch_id });
            log::error("[TWITCHAPI] Error updating twurple token", fields);
        }
    }

    async fn toggle(&self, token: &str, disabled: bool) {
        let Some(channel) = self.app.find(Who::Token(token)).await else {
            return;
        };
        let streamer = channel.view().streamer;
        let fields = json!({ "channel": streamer.name, "token": token });
        if self.is_repeated(token, disabled) {
            log::info("[TOGGLE] Skipping duplicate toggle message", fields);
            return;
        }
        let (message, context) = if disabled {
            ("[GSI] Disabling client", "disabled")
        } else {
            self.app.events.emit("enable", [json!(streamer.twitch_id)]);
            ("[GSI] Enabling client", "enabled")
        };
        log::info(message, fields);
        channel.update(|state| state.disabled = disabled);
        let text = self.app.t(&streamer, "toggle", json!({ "context": context }));
        self.app.send_always(&streamer, &text);
    }

    fn clear_disabled(&self, token: &str) {
        self.app.chat.emit("clear-disable-cache", [json!({ "userId": token })]);
    }

    fn send_record(&self, token: &str, adjusted: bool) {
        if let Some(channel) = self.channel(token) {
            self.app.send_record(&channel, adjusted);
        }
    }

    fn send_medal(&self, token: &str) {
        if let Some(channel) = self.channel(token) {
            self.app.send_medal(&channel);
        }
    }

    fn send_refresh(&self, token: &str, what: &str) {
        self.app.overlays.send(token, "refresh-settings", what);
    }

    fn say(&self, token: &str, text: &str) {
        if let Some(channel) = self.channel(token) {
            self.app.send(&channel.view().streamer, text);
        }
    }

    fn translations(&self) -> Arc<I18n> {
        self.app.translations()
    }
}

impl verification::Streamers for Service {
    fn is_playing(&self, user_id: &str, match_id: &str) -> bool {
        self.channel(user_id).is_some_and(|channel| channel.view().match_id() == Some(match_id))
    }

    async fn result_written(&self, row: &Match, won: bool, is_correction: bool) {
        let Some(channel) = self.channel(&row.user_id) else {
            return;
        };
        let streamer = channel.view().streamer;
        let is_current_account = row.steam_id.is_some() && row.steam_id == streamer.steam_id;
        if row.lobby_type == Some(RANKED) && is_current_account {
            let size = if row.is_party { PARTY_MMR } else { SOLO_MMR };
            // The opposite result was already counted.
            let size = if is_correction { size * 2.0 } else { size };
            let change = MmrChange {
                token: &row.user_id,
                steam_id: row.steam_id,
                current: streamer.mmr,
                new: streamer.mmr + if won { size } else { -size },
                force: false,
                tell_chat: false,
            };
            if let Err(error) = self.app.update_mmr(change).await {
                let fields = json!({ "error": error.to_string(), "matchId": row.match_id });
                log::error("[VERIFY] MMR update failed", fields);
            }
        }
        if let Some(prediction_id) = row.prediction_id.as_deref().filter(|_| !is_correction) {
            self.app.close_prediction_by_id(&streamer, prediction_id, &row.match_id, won).await;
        }
        self.app.send_record(&channel, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltips_hold_only_what_the_packet_has() {
        let packet = json!({
            "abilities": { "ability0": { "name": "lion_impale" }, "ability2": {} },
            "hero": { "id": 26 },
            "items": {
                "neutral0": { "name": "item_x" }, "slot0": { "name": "empty" },
                "slot8": { "name": "item_tango" }, "stash0": { "name": "item_no" }
            }
        });
        let expected = json!({
            "abilities": ["lion_impale", null], "hero": 26, "heroes": [26, null],
            "items": ["empty", "item_tango"], "neutral": "item_x"
        });
        assert_eq!(tooltips(packet.as_object().unwrap(), &[Some(26), None]), expected);
        let nothing = json!({ "abilities": [], "heroes": [], "items": [] });
        assert_eq!(tooltips(&Object::new(), &[]), nothing);
    }
}
