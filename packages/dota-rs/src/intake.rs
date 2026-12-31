//! Receives packets and acts on them. Port of `validate-token.ts`, `event-handler.ts`,
//! `newdata.ts` and the overlay half of `gsi-handler.ts`.

use std::sync::Arc;
use std::time::Duration;

use dotabod_common::{disable, log, time};
use jiff::Timestamp;
use serde_json::{json, Value};

use tokio::time::Instant;

use crate::accounts::Who;
use crate::app::{App, Lookup};
use crate::channel::Channel;
use crate::commands::table::MATCH_COMMANDS;
use crate::error::Error;
use crate::events::INDEX;
use crate::game::Game;
use crate::http::Reply;
use crate::objectives::{Aegis, Roshan};
use crate::overlay::{blocker, minimap_status, Blocker, MINIMAP_LISTS};
use crate::packet::{get, is_arcade, is_playing_match, is_spectator, Object};
use crate::reminders::{find_items, has_scroll, is_past_opening, scroll_message, Idle, Notice};
use crate::streamer::Gate;

const OK: Reply = Reply { body: r#"{"status":"ok"}"#, hold: false };
const OFFLINE: Reply = Reply { body: r#"{"error":"Stream offline"}"#, hold: true };
const INVALID: Reply =
    Reply { body: r#"{"error":"Invalid token, skipping auth check"}"#, hold: true };
const MISSING: Reply =
    Reply { body: r#"{"error":"Invalid request! No token provided."}"#, hold: false };
const PENDING: Reply = Reply {
    body: r#"{"error":"Still validating token, skipping requests until auth"}"#,
    hold: false,
};

const DRAFT: &str = "DOTA_GAMERULES_STATE_PLAYER_DRAFT";
const TURBO: f64 = 23.0;
/// How long an account counts as playing after it was first seen.
const SHARING_SECONDS: u64 = 60;
const TELL_SHARING_EVERY: Duration = Duration::from_secs(5 * 60);
const STATS_TIMEOUT: Duration = Duration::from_secs(10);
const STATS_RETRY: Duration = Duration::from_secs(5);

impl App {
    /// Takes a packet from Dota and returns what to answer.
    pub async fn receive(self: &Arc<Self>, packet: Object) -> Reply {
        // Bad tokens count too, because this measures the tunnel.
        self.health.record();
        let token = match get(&packet, &["auth", "token"]) {
            None | Some(Value::Null) => return INVALID,
            Some(Value::Number(number)) if number.as_f64() == Some(0.0) => return INVALID,
            Some(Value::String(token)) => token.clone(),
            Some(_) => return MISSING,
        };
        let channel = match self.look_up(Who::Token(&token)).await {
            Lookup::Found(channel) => channel,
            Lookup::Blocked => return INVALID,
            Lookup::Running => return PENDING,
        };
        self.signals.gsi_seen(&token);
        let received = channel.update(|state| {
            let (now, is_dev) = (Instant::now(), self.config.is_dev);
            let was_blocked = state.game.multi_account.is_some();
            // An account of another user must not hold back the streamer's own game.
            if !was_blocked && state.session.is_from_another_game(&packet, now, is_dev) {
                return Err(OK);
            }
            let tick = state.session.receive(packet, now, is_dev).ok_or(OFFLINE)?;
            Ok((tick, was_blocked))
        });
        let (tick, was_blocked) = match received {
            Ok(received) => received,
            Err(reply) => return reply,
        };
        // Before the events, or a match that ends in this packet would be missed.
        if was_blocked {
            self.link_account(&channel).await;
        }
        for event in tick.events(&INDEX) {
            self.dispatch(&channel, &event.name, event.data.into_owned());
        }
        let app = Arc::clone(self);
        let work = async move { app.on_packet(&channel, &tick.packet, was_blocked).await };
        self.backlog.start(work).await;
        OK
    }

    /// Dota does not wait for this, so two packets of a streamer can overlap.
    async fn on_packet(self: &Arc<Self>, channel: &Arc<Channel>, packet: &Object, is_linked: bool) {
        let view = channel.view();
        if view.disabled || !view.online || view.multi_account {
            return;
        }
        let link = async {
            if !is_linked {
                self.link_account(channel).await;
            }
        };
        let ((), blockers, play) =
            tokio::join!(link, self.update_blocker(channel), self.play(channel, packet));
        self.check(channel, "setupOBSBlockers", blockers);
        self.check(channel, "newdata", play);
    }

    /// Logs an error, unless every packet fails with it because Redis is away.
    pub(crate) fn check(&self, channel: &Channel, name: &str, result: Result<(), Error>) {
        let Err(error) = result else {
            return;
        };
        if self.store.is_ready() && !error.is_loading() {
            let fields =
                json!({ "error": error.to_string(), "eventName": name, "token": &*channel.token });
            log::error("Error handling event", fields);
        }
    }

    async fn play(self: &Arc<Self>, channel: &Arc<Channel>, packet: &Object) -> Result<(), Error> {
        let view = channel.view();
        let is_dev = self.config.is_dev;
        // The first packet of a match does not list its state as changed.
        let is_draft = view.text(&["map", "game_state"]) == Some(DRAFT);
        if let Some(match_id) = view.match_id().filter(|_| is_draft) {
            if is_playing_match(packet, false, is_dev) && self.draft_starts.insert(match_id) {
                self.dispatch(channel, "map:game_state", DRAFT.into());
            }
        }
        let has_winner = view.text(&["map", "win_team"]).is_some_and(|team| team != "none");
        if !is_playing_match(packet, true, is_dev) || has_winner {
            return Ok(());
        }

        let slot = match channel.update(|state| state.game.hero_slot) {
            Some(slot) => slot,
            None => {
                let slot = self.store.get_number(&channel.key("playingHeroSlot")).await?;
                let slot = slot.map(|slot| slot as i64);
                channel.update(|state| state.game.hero_slot = Some(slot));
                slot
            }
        };
        let purchaser = view.get(&["items", "teleport0", "purchaser"]).and_then(Value::as_i64);
        if let (None, Some(purchaser)) = (slot, purchaser) {
            return self.start_match(channel, purchaser).await;
        }

        self.handle_new_events(channel, packet);
        let bets = async {
            let keys = [channel.key("matchId"), sharing_key(channel)];
            let [tracked, active] = self.store.get_two(&keys).await?;
            let (data, bets) = tokio::join!(
                self.load_match_data(channel, tracked.as_deref(), active.as_deref()),
                self.open_bets(channel, tracked.as_deref()),
            );
            self.check(channel, "newdata", data);
            bets
        };
        let (treads, bets, midas, scroll, neutral) = tokio::join!(
            self.count_treads(channel, packet),
            bets,
            self.remind_midas(channel, packet),
            self.remind_scroll(channel, packet),
            self.announce_neutral_items(channel, packet),
        );
        for result in [treads, bets, midas, scroll, neutral] {
            self.check(channel, "newdata", result);
        }
        Ok(())
    }

    /// The first inventory shows that the match has begun.
    async fn start_match(self: &Arc<Self>, channel: &Arc<Channel>, slot: i64) -> Result<(), Error> {
        // Until this works every packet comes back here, and would announce the match again.
        self.store.set(&channel.key("playingHeroSlot"), &slot.to_string()).await?;
        let is_first = channel.update(|state| {
            let is_first = state.game.hero_slot == Some(None);
            if is_first {
                state.game.hero_slot = Some(Some(slot));
            }
            is_first
        });
        let view = channel.view();
        let streamer = &view.streamer;
        if !is_first || streamer.steam_id.is_none() {
            return Ok(());
        }
        // The state in Redis can be reset while a match is still running. Matches against bots all
        // have the ID 0.
        if let Some(match_id) = view.match_id().filter(|id| *id != "0") {
            // Two streamers can play the same match.
            if !self.announced_matches.insert(&channel.key(match_id)) {
                return Ok(());
            }
        }
        let commands: Vec<_> = MATCH_COMMANDS
            .iter()
            .filter(|(_, setting)| streamer.is_on(setting))
            .map(|(command, _)| *command)
            .collect();
        if !commands.is_empty() {
            let options = json!({ "commandList": commands.join(" · ") });
            let text = self.t(streamer, "matchFound", options);
            self.say_now(streamer, Gate::Chatter("commandsReady"), &text);
        }
        // Only fails without the task that runs them, as in tests.
        let _ = self.started.send(Arc::clone(channel));
        Ok(())
    }

    /// Finds the kind of match, which decides whether MMR changes.
    async fn load_match_data(
        self: &Arc<Self>,
        channel: &Channel,
        match_id: Option<&str>,
        active: Option<&str>,
    ) -> Result<(), Error> {
        let is_match = |id: &&str| id.parse::<f64>().is_ok_and(|id| id != 0.0);
        let (Some(match_id), Some(steam_id)) =
            (match_id.filter(is_match), channel.view().streamer.steam_id)
        else {
            return Ok(());
        };
        if self.is_shared(channel, match_id, steam_id, active).await {
            return Ok(());
        }
        let now = Instant::now();
        let is_due = channel.update(|state| {
            let game = &mut state.game;
            if game.lobby_checked.as_deref() == Some(match_id)
                || game.lobby_retry_at.is_some_and(|at| now < at)
            {
                return false;
            }
            game.lobby_retry_at = Some(now + STATS_RETRY);
            true
        });
        if !is_due {
            return Ok(());
        }
        let key = |name: &str| format!("{match_id}:{}:{name}", channel.token);
        let [server, lobby] = self.store.get_two(&[key("steamServerId"), key("lobbyType")]).await?;
        let server = server.filter(|server| !server.is_empty());
        // Nothing stores the server while Dotabod does not add streamers as friends.
        if let (Some(server), None, false) = (server, lobby, channel.view().streamer.is_high_mmr())
        {
            let request = json!({
                "match_id": match_id, "refetchCards": true, "steam_server_id": server,
                "token": &*channel.token
            });
            let answer = self.steam.request("getRealTimeStats", [request], STATS_TIMEOUT).await;
            let Ok(game) = answer else {
                return Ok(());
            };
            let text = |key: &str| game["match"][key].to_string();
            if game["match"]["lobby_type"].is_number() {
                let stored =
                    [(key("lobbyType"), text("lobby_type")), (key("gameMode"), text("game_mode"))];
                self.store.set_all(&stored).await?;
            }
        }
        channel.update(|state| state.game.lobby_checked = Some(match_id.to_owned()));
        Ok(())
    }

    /// Whether another person already uses the streamer's setup in this minute. Warns about it.
    async fn is_shared(
        self: &Arc<Self>,
        channel: &Channel,
        match_id: &str,
        steam_id: u32,
        active: Option<&str>,
    ) -> bool {
        let mut active: Vec<String> =
            active.and_then(|list| serde_json::from_str(list).ok()).unwrap_or_default();
        let own = steam_id.to_string();
        if !active.contains(&own) {
            active.push(own.clone());
            let (key, list) = (sharing_key(channel), json!(active).to_string());
            if let Err(error) = self.store.set_for(&key, SHARING_SECONDS, &list).await {
                self.check(channel, "account sharing", Err(error.into()));
                return false;
            }
        }
        let view = channel.view();
        let streamer = &view.streamer;
        let is_linked =
            |id: &String| streamer.accounts.iter().any(|one| one.steam_id.to_string() == *id);
        if active[0] == own || active.iter().all(is_linked) {
            return false;
        }
        let now = Instant::now();
        let tells = channel.update(|state| {
            let told = &mut state.game.sharing_told;
            told.retain(|(_, at)| now - *at <= TELL_SHARING_EVERY);
            let is_new = told.iter().all(|(id, _)| *id != steam_id);
            if is_new {
                told.push((steam_id, now));
            }
            is_new
        });
        if tells {
            let name = view.text(&["player", "name"]).unwrap_or("Unknown");
            let fields = json!({
                "accountName": name, "allActiveSteamIds": active, "blockedSteam32Id": steam_id,
                "primarySteam32Id": active[0], "token": &*channel.token
            });
            let message = "[ACCOUNT_SHARING] Multiple Steam accounts detected for token - \
                blocking additional account";
            log::warn(message, fields);
            let metadata = json!({
                "account_name": name, "all_active_steam_ids": active,
                "block_reason": "Multiple Steam accounts sending GSI data to same token",
                "blocked_steam32_id": own, "conflict_detected_at": time::iso(Timestamp::now()),
                "current_match_id": match_id, "primary_steam32_id": active[0]
            });
            let reason = disable::Reason::AccountSharing;
            disable::notify(&self.database, &channel.token, reason, metadata).await;
            let text = self.t(streamer, "accountSharing.blocked", json!({ "accountName": name }));
            self.say(streamer, Gate::None, text);
        }
        true
    }

    /// Counts the mana saved with Power Treads, and keeps it in Redis.
    async fn count_treads(&self, channel: &Channel, packet: &Object) -> Result<(), Error> {
        let has_treads = !find_items(packet, &["item_power_treads"], false).is_empty();
        let treads = channel.update(|state| {
            let is_counted = has_treads
                && state
                    .streamer()
                    .settings
                    .chatter_is_on("powerTreads", state.streamer().subscription.as_ref());
            let game = &mut state.game;
            let is_changed = is_counted && game.treads.update(packet);
            (is_changed || game.treads_unsaved).then_some(game.treads)
        });
        let Some(treads) = treads else {
            return Ok(());
        };
        let data = json!({ "treadsData": {
            "manaAtLastToggle": treads.mana_at_last_toggle, "manaSaved": treads.mana_saved,
            "treadToggles": treads.toggles
        } });
        let saved = self.store.set_json(&channel.key("treadtoggle"), &data).await;
        channel.update(|state| state.game.treads_unsaved = saved.is_err());
        Ok(saved?)
    }

    async fn remind_midas(
        self: &Arc<Self>,
        channel: &Channel,
        packet: &Object,
    ) -> Result<(), Error> {
        let Some(charges) = find_items(packet, &["item_hand_of_midas"], true)
            .first()
            .map(|item| item["charges"].as_f64())
        else {
            return Ok(());
        };
        let change = |idle: &mut Idle, now| idle.midas(charges, now);
        let notice = self.track_idle(channel, "passiveMidas", |game| &mut game.midas, change);
        let streamer = channel.view().streamer;
        let text = match notice.await? {
            Some(Notice::Idle) => {
                self.t(&streamer, "chatters.midas", json!({ "emote": "massivePIDAS" }))
            }
            Some(Notice::Resolved(seconds)) => {
                let options = json!({ "emote": "Madge", "seconds": seconds });
                self.t(&streamer, "midasUsed", options)
            }
            None => return Ok(()),
        };
        self.say(&streamer, Gate::Chatter("midas"), text);
        Ok(())
    }

    async fn remind_scroll(
        self: &Arc<Self>,
        channel: &Channel,
        packet: &Object,
    ) -> Result<(), Error> {
        if !is_past_opening(packet) {
            return Ok(());
        }
        let has_scroll = has_scroll(packet);
        let change = |idle: &mut Idle, now| idle.scroll(has_scroll, now);
        let notice = self.track_idle(channel, "passiveTp", |game| &mut game.scroll, change);
        let streamer = channel.view().streamer;
        let name = format!("@{}", streamer.name);
        let text = match notice.await? {
            Some(Notice::Idle) => {
                let options = json!({ "channel": name, "emote": "HECANT" });
                self.t(&streamer, "chatters.noTp", options)
            }
            Some(Notice::Resolved(seconds)) => {
                let options = json!({ "channel": name, "emote": "Okayeg 👍", "seconds": seconds });
                self.t(&streamer, scroll_message(packet), options)
            }
            None => return Ok(()),
        };
        self.say(&streamer, Gate::Chatter("noTp"), text);
        Ok(())
    }

    /// Redis is only read once per match and written when something changes. If it fails, the
    /// next packet starts from what is stored, so that a reminder is neither lost nor repeated.
    async fn track_idle(
        &self,
        channel: &Channel,
        name: &str,
        field: fn(&mut Game) -> &mut Option<Idle>,
        change: impl FnOnce(&mut Idle, i64) -> Option<Notice>,
    ) -> Result<Option<Notice>, Error> {
        let key = channel.key(name);
        if channel.update(|state| field(&mut state.game).is_none()) {
            let stored = self.store.get_json(&key).await?.unwrap_or_default();
            let millis = |name: &str| stored[name].as_i64().unwrap_or_default();
            let idle = Idle { since: millis("firstNoticedPassive"), told: millis("told") };
            channel.update(|state| {
                field(&mut state.game).get_or_insert(idle);
            });
        }
        let changed = channel.update(|state| {
            let idle = field(&mut state.game).as_mut()?;
            let before = *idle;
            let notice = change(idle, Timestamp::now().as_millisecond());
            (*idle != before).then_some((*idle, notice))
        });
        let Some((idle, notice)) = changed else {
            return Ok(None);
        };
        let data = json!({ "firstNoticedPassive": idle.since, "told": idle.told });
        if let Err(error) = self.store.set_json(&key, &data).await {
            channel.update(|state| *field(&mut state.game) = None);
            return Err(error.into());
        }
        Ok(notice)
    }

    async fn announce_neutral_items(
        self: &Arc<Self>,
        channel: &Channel,
        packet: &Object,
    ) -> Result<(), Error> {
        let streamer = channel.view().streamer;
        let gate = Gate::Chatter("neutralItems");
        if !channel.update(|state| state.game.neutral_items.is_due(packet))
            || !streamer.may_say(gate)
        {
            return Ok(());
        }
        let is_turbo = self.is_turbo(channel).await?;
        let clock = get(packet, &["map", "clock_time"]).and_then(Value::as_f64);
        let tiers = channel
            .update(|state| state.game.neutral_items.take(clock.unwrap_or_default(), is_turbo));
        for tier in tiers {
            let text = self.t(&streamer, "neutralItems.tierAvailable", json!({ "tier": tier }));
            self.say(&streamer, gate, text);
        }
        Ok(())
    }

    /// Timers run twice as fast in this game mode.
    pub(crate) async fn is_turbo(&self, channel: &Channel) -> Result<bool, Error> {
        let Some(match_id) = self.store.get(&channel.key("matchId")).await? else {
            return Ok(false);
        };
        let key = format!("{match_id}:{}:gameMode", channel.token);
        Ok(self.store.get_number(&key).await? == Some(TURBO))
    }

    /// Tells the overlay what to hide, and notices that a match is over.
    async fn update_blocker(self: &Arc<Self>, channel: &Arc<Channel>) -> Result<(), Error> {
        let view = channel.view();
        let Some(packet) = &view.packet else {
            return Ok(());
        };
        let state = view.text(&["map", "game_state"]).unwrap_or_default();
        let (last, retries) = channel.update(|state| (state.game.block, state.game.retry_ending));
        let next = match blocker(packet, state) {
            Blocker::Type(next) => next,
            // The overlay hides nothing already.
            Blocker::LeftMatch if last.flatten().is_none() && !retries => return Ok(()),
            Blocker::LeftMatch => {
                self.send_block(channel, packet, state, None);
                // Without Redis the match cannot be closed. Come back here with the next packet.
                if let Err(error) = self.store.get(&channel.key("matchId")).await {
                    channel.update(|state| state.game.block = last);
                    return Err(error.into());
                }
                if let Err(error) = self.clear_extension(channel).await {
                    let message = "err sendExtensionPubSubBroadcastMessageIfChanged";
                    log::error(message, json!({ "error": error.to_string() }));
                }
                self.close_bets(channel, None, None).await;
                return Ok(());
            }
        };
        if next == Some("playing") {
            if let Some(match_id) = view.match_id().filter(|id| *id != "0") {
                channel.update(|state| state.game.snapshot.record(match_id, packet));
            }
        }
        if last == Some(next) && !(retries && next.is_none()) {
            return Ok(());
        }
        let is_watching = is_spectator(packet) || is_arcade(packet);
        if next == Some("playing") {
            self.send_minimap(channel);
        }
        if is_watching || next == Some("playing") {
            self.send_medal(channel);
            self.send_record(channel, false);
        }
        self.send_block(channel, packet, state, next);
        match next {
            Some("spectator") => self.send_notable_players(channel).await,
            Some("playing") => self.send_timers(channel).await?,
            // The main menu or the end of a match. Some clients send nothing after that.
            None => match self.store.get(&channel.key("matchId")).await {
                Ok(tracked) if tracked.as_ref().is_some_and(|id| !id.is_empty()) => {
                    self.close_bets(channel, None, None).await;
                }
                Ok(_) => {}
                Err(error) => {
                    channel.update(|state| state.game.block = last);
                    return Err(error.into());
                }
            },
            _ => {}
        }
        Ok(())
    }

    fn send_block(
        &self,
        channel: &Channel,
        packet: &Object,
        state: &str,
        kind: Option<&'static str>,
    ) {
        channel.update(|state| state.game.block = Some(kind));
        let mut block = json!({ "state": state, "type": kind });
        for (key, path) in [("matchId", ["map", "matchid"]), ("team", ["player", "team_name"])] {
            if let Some(value) = get(packet, &path) {
                block[key] = value.clone();
            }
        }
        self.overlays.send(&channel.token, "block", &block);
    }

    /// Roshan and Aegis, for an overlay that was opened again or a streamer who came back.
    async fn send_timers(&self, channel: &Channel) -> Result<(), Error> {
        let keys = [channel.key("aegis"), channel.key("roshan")];
        let (aegis, roshan) =
            tokio::join!(self.store.get_json(&keys[0]), self.store.get_json(&keys[1]));
        if let Some(aegis) = aegis?.as_ref().and_then(Aegis::from_json) {
            self.send_aegis(channel, aegis);
        }
        if let Some(roshan) = roshan?.as_ref().and_then(Roshan::from_json) {
            self.send_roshan(channel, roshan);
        }
        Ok(())
    }

    /// Only testers have the overlay that hides the minimap.
    fn send_minimap(&self, channel: &Channel) {
        let view = channel.view();
        let (Some(packet), true) = (&view.packet, view.online && view.streamer.beta_tester) else {
            return;
        };
        if view.streamer.is_on("minimap-blocker") {
            for list in MINIMAP_LISTS {
                self.overlays.send(&channel.token, &format!("DATA_{list}"), &json!([]));
            }
            self.overlays.send(&channel.token, "STATUS", &minimap_status(packet));
        }
    }

    /// Hides the item tooltips of the Twitch extension once the match is over.
    async fn clear_extension(&self, channel: &Channel) -> Result<(), Error> {
        const NOTHING: &str = "null";
        let key = channel.key("lastMessage");
        let twitch_id = &channel.view().streamer.twitch_id;
        if self.store.get(&key).await?.as_deref() == Some(NOTHING) || twitch_id.is_empty() {
            return Ok(());
        }
        self.twitch.broadcast(twitch_id, NOTHING).await?;
        Ok(self.store.set(&key, NOTHING).await?)
    }

    /// Sends the current state to an overlay that just connected.
    pub async fn overlay_connected(self: &Arc<Self>, token: &str) {
        let Some(channel) = self.channels.get(Who::Token(token)) else {
            return;
        };
        let view = channel.view();
        if view.disabled || !view.online {
            return;
        }
        self.send_minimap(&channel);
        self.send_medal(&channel);
        self.send_record(&channel, false);
        // After a restart overlays come back before the first packet. That packet can be the last of a
        // match, which is only closed if nothing was sent yet.
        channel.update(|state| state.game.block = state.game.block.map(|_| None));
        if self.is_fresh(&view) {
            let result = self.update_blocker(&channel).await;
            self.check(&channel, "setupOBSBlockers", result);
        } else {
            self.send_nothing(token);
        }
    }

    fn send_nothing(&self, token: &str) {
        let block = json!({ "matchId": null, "state": "GSI_STALE", "team": null, "type": null });
        self.overlays.send(token, "block", &block);
        self.overlays.send(token, "notable-players", &json!([]));
    }

    /// Hides the overlays of streamers whose Dota stopped sending, and frees old packets. Call
    /// every 15 seconds.
    pub fn expire_packets(&self) {
        let now = Instant::now();
        for channel in self.channels.all() {
            let is_stale = channel.update(|state| {
                state.session.expire(now);
                let is_fresh = state
                    .session
                    .received_at()
                    .is_some_and(|received| self.health.is_fresh(received, now));
                let is_shown = state.game.block.flatten().is_some();
                let is_stale =
                    is_shown && !is_fresh && !state.disabled && state.session.is_online();
                if is_stale {
                    state.game.block = Some(None);
                }
                is_stale
            });
            if is_stale {
                self.send_nothing(&channel.token);
            }
        }
    }

    /// Called when the Steam service has stored a complete roster.
    pub async fn roster_stored(self: &Arc<Self>, token: &str, match_id: &str) {
        let Some(channel) = self.channels.get(Who::Token(token)) else {
            return;
        };
        let view = channel.view();
        if view.disabled || !view.online || view.multi_account {
            return;
        }
        if let Ok(Some(tracked)) = self.store.get(&channel.key("matchId")).await {
            if tracked == match_id {
                self.send_notable_players(&channel).await;
            }
        }
    }
}

fn sharing_key(channel: &Channel) -> String {
    format!("token:{}:activeSteam32Ids", channel.token)
}
