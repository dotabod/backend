//! Reacts to what changed in a match. Port of the handlers in `gsi-events`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use dotabod_common::log;
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::time::{sleep, Instant};

use crate::app::App;
use crate::bets::Team;
use crate::changes::EventIndex;
use crate::channel::{Channel, View};
use crate::clips::Screen;
use crate::cosmetics::is_enabled;
use crate::error::Error;
use crate::game_events::select_new;
use crate::heroes::{by_id, display_name, name_or_color};
use crate::objectives::{Aegis, Roshan};
use crate::packet::{get, is_playing_match, Object};
use crate::reminders::find_items;
use crate::streamer::{Gate, Streamer};
use crate::translation::{self, chat_lines, merge_lines, speaker_label, Target};

/// The changes that have a handler.
pub(crate) static INDEX: LazyLock<EventIndex> = LazyLock::new(|| {
    EventIndex::new([
        "hero:alive",
        "hero:id",
        "hero:name",
        "hero:smoked",
        "map:game_state",
        "map:paused",
        "map:win_team",
        "player:deaths",
        "player:kill_list",
        "player:kill_streak",
    ])
});

const EVENT_TYPES: [&str; 8] = [
    "roshan_killed",
    "aegis_picked_up",
    "aegis_denied",
    "tip",
    "bounty_rune_pickup",
    "courier_killed",
    "chat_message",
    "generic_event",
];
/// The names of Dota's announcements, one per line.
const ANNOUNCEMENTS: &str = include_str!("../data/announcements.txt");
const LOG_UNKNOWN_EVERY: Duration = Duration::from_secs(60 * 60);

/// More kills or runes may follow right away.
const COLLECT_FOR: Duration = Duration::from_secs(15);
const TRANSLATE_AFTER: Duration = Duration::from_secs(5);
const EARLIER_CHAT_FOR: Duration = Duration::from_secs(60);
/// Everyone near the smoke has the buff by then.
const SMOKE_SETTLES_AFTER: Duration = Duration::from_secs(3);
/// Later runes are not contested by everyone.
const FIRST_RUNES_UNTIL: f64 = 120.0;

/// Items that could have prevented a death, and whether they need charges.
const SAVING_ITEMS: [(&str, &str, bool); 8] = [
    ("item_magic_stick", "magic stick", true),
    ("item_magic_wand", "magic wand", true),
    ("item_faerie_fire", "faerie fire", false),
    ("item_cheese", "cheese", false),
    ("item_holy_locket", "holy locket", true),
    ("item_mekansm", "mek", false),
    ("item_satanic", "satanic", false),
    ("item_guardian_greaves", "greaves", false),
];

/// When an event without a handler was last logged.
#[derive(Default)]
pub struct UnknownEvents(Mutex<HashMap<String, Instant>>);

impl UnknownEvents {
    fn is_due(&self, name: &str) -> bool {
        let mut logged = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if logged.get(name).is_some_and(|at| now - *at < LOG_UNKNOWN_EVERY) {
            return false;
        }
        logged.insert(name.to_owned(), now);
        true
    }
}

fn index(event: &Value, key: &str) -> Option<usize> {
    usize::try_from(event[key].as_u64()?).ok()
}

impl App {
    /// Starts the handler of a change or game event, unless the streamer is not to be served.
    pub(crate) fn dispatch(self: &Arc<Self>, channel: &Arc<Channel>, name: &str, data: Value) {
        let view = channel.view();
        if view.disabled || !view.online || view.multi_account {
            return;
        }
        let (app, channel, name) = (Arc::clone(self), Arc::clone(channel), name.to_owned());
        tokio::spawn(async move {
            let result = app.handle(&channel, &name, &data).await;
            app.check(&channel, &name, result);
        });
    }

    async fn handle(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        name: &str,
        data: &Value,
    ) -> Result<(), Error> {
        let view = channel.view();
        if name == "map:game_state" {
            return self.on_game_state(channel, &view, data.as_str().unwrap_or_default()).await;
        }
        let Some(packet) = view.packet.as_ref().filter(|_| view.is_playing(self.config.is_dev))
        else {
            return Ok(());
        };
        match name {
            "hero:alive" => self.on_alive(channel, data).await,
            "hero:id" => {
                let (cosmetics, feature) =
                    tokio::join!(self.announce_cosmetics(channel), self.announce_feature(channel));
                let () = cosmetics;
                feature
            }
            "hero:name" => self.on_hero(channel, &view, data).await,
            "hero:smoked" if data == true => {
                let hero = self.hero_name(channel, &view).await?;
                let options =
                    json!({ "emote": "Shush", "heroName": hero.as_deref().unwrap_or("We") });
                let text = self.t(&view.streamer, "chatters.smoked", options);
                self.say(&view.streamer, Gate::Chatter("smoke"), text);
                Ok(())
            }
            "map:paused" => {
                self.on_pause(channel, &view.streamer, data);
                Ok(())
            }
            "map:win_team" => self.on_winner(channel, &view, data).await,
            "player:deaths" => self.on_death(channel, &view, packet, data).await,
            "player:kill_list" => self.on_kills(channel, data).await,
            "player:kill_streak" => self.on_streak(channel, &view, data).await,
            "event:aegis_denied" => self.on_aegis_denied(&view, data).await,
            "event:aegis_picked_up" => self.on_aegis(channel, &view, packet, data).await,
            "event:bounty_rune_pickup" => self.on_bounty(channel, &view, data).await,
            "event:chat_message" => self.on_chat(channel, &view, data).await,
            "event:generic_event" => self.on_announcement(channel, &view, data).await,
            "event:roshan_killed" => self.on_roshan(channel, &view, packet, data).await,
            "event:tip" => self.on_tip(channel, &view, data).await,
            _ => Ok(()),
        }
    }

    /// Dota lists each event in several packets, and some in only one.
    pub(crate) fn handle_new_events(self: &Arc<Self>, channel: &Arc<Channel>, packet: &Object) {
        let Some(events) = packet.get("events").and_then(Value::as_array) else {
            return;
        };
        let new = channel.update(|state| select_new(&mut state.game.seen_events, events));
        for event in new {
            let kind = event["event_type"].as_str().unwrap_or_default();
            self.dispatch(channel, &format!("event:{kind}"), event.clone());
            self.log_unknown(kind, event);
        }
    }

    /// New kinds of events appear with patches.
    fn log_unknown(&self, kind: &str, event: &Value) {
        let data: Option<Value> =
            event["data"].as_str().and_then(|text| serde_json::from_str(text).ok());
        let announcement = data.as_ref().and_then(|data| data["type"].as_str());
        let unknown = [
            (!EVENT_TYPES.contains(&kind)).then(|| format!("event:{kind}")),
            announcement
                .filter(|name| ANNOUNCEMENTS.lines().all(|known| known != *name))
                .map(|name| format!("message:{name}")),
        ];
        let unknown: Vec<_> = unknown.into_iter().flatten().collect();
        if unknown.iter().filter(|name| self.unknown_events.is_due(name)).count() > 0 {
            let fields = json!({
                "dataWasJsonParsed": data.is_some(), "event": event,
                "unknownDiagnosticKeys": unknown
            });
            log::info("[NEWEVENT]", fields);
        }
    }

    /// The name of the streamer's hero, from the start of the match if possible.
    async fn hero_name(&self, channel: &Channel, view: &View) -> Result<Option<String>, Error> {
        let stored = self.store.get(&channel.key("playingHero")).await?;
        let key = stored.as_deref().or(view.text(&["hero", "name"]));
        Ok(key.and_then(display_name).map(|name| name.into_owned()))
    }

    async fn hero_slot(&self, channel: &Channel) -> Result<Option<i64>, Error> {
        if let Some(slot) = channel.update(|state| state.game.hero_slot) {
            return Ok(slot);
        }
        let slot = self.store.get_number(&channel.key("playingHeroSlot")).await?;
        Ok(slot.map(|slot| slot as i64))
    }

    async fn playing_team(&self, channel: &Channel, view: &View) -> Result<Option<Team>, Error> {
        let stored = self.store.get(&channel.key("playingTeam")).await?;
        Ok(stored.as_deref().or(view.text(&["player", "team_name"])).and_then(Team::parse))
    }

    async fn on_game_state(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        view: &View,
        state: &str,
    ) -> Result<(), Error> {
        let is_dev = self.config.is_dev;
        if !view.packet.as_ref().is_some_and(|packet| is_playing_match(packet, false, is_dev)) {
            return Ok(());
        }
        self.announce_cosmetics(channel).await;
        // Below this level the names can be found without clips.
        let wants_clips =
            view.streamer.is_high_mmr() && !view.streamer.is_on("disableAutoClipping");
        let Some(screen) = Screen::of_state(state).filter(|_| wants_clips) else {
            return Ok(());
        };
        let match_id = view.match_id().unwrap_or_default();
        let is_wanted = match screen {
            Screen::Draft => {
                self.draft_starts.insert(match_id);
                self.draft_clips.insert(match_id)
            }
            Screen::Strategy => true,
            Screen::Game => self.config.reads_game_clips && self.game_clips.insert(match_id),
        };
        if is_wanted && !view.streamer.twitch_id.is_empty() {
            self.schedule_clip(view, screen).await;
        }
        Ok(())
    }

    /// The streamer picked another hero, so bets on the first one are refunded.
    async fn on_hero(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        view: &View,
        data: &Value,
    ) -> Result<(), Error> {
        let Some(hero) = data.as_str().filter(|_| view.streamer.is_on("bets")) else {
            return Ok(());
        };
        let keys = [channel.key("playingHero"), channel.key("matchId")];
        let [old, match_id] = self.store.get_two(&keys).await?;
        if let Some(old) = old.filter(|old| !old.is_empty() && old != hero) {
            let Some(match_id) = match_id.filter(|id| !id.is_empty()) else {
                let fields = json!({ "token": &*channel.token });
                log::error("No matchId found for hero:name event", fields);
                return Ok(());
            };
            if view.match_id().is_some_and(|id| id != match_id) {
                // A new match, which gets its own bet.
                let fields = json!({
                    "gsiMatchId": view.match_id(), "redisMatchId": match_id,
                    "token": &*channel.token
                });
                let message = "[BETS] Ignoring hero change - different match detected";
                log::info(message, fields);
                return Ok(());
            }
            let prediction = self.open_prediction_of(&channel.token, &match_id).await?;
            // At once, because viewers are betting on the wrong hero.
            if let Some(prediction) = &prediction {
                self.refund(&view.streamer.twitch_id, prediction).await;
            }
            let (app, own, new) = (Arc::clone(self), Arc::clone(channel), hero.to_owned());
            let delay = view.streamer.chat_delay(self.config.is_dev);
            self.queue.add(delay, async move {
                app.reopen_bet(&own, prediction.as_deref(), &old, &new, &match_id).await;
            });
        }
        Ok(self.store.set(&keys[0], hero).await?)
    }

    async fn reopen_bet(
        self: &Arc<Self>,
        channel: &Channel,
        refunded: Option<&str>,
        old: &str,
        new: &str,
        match_id: &str,
    ) {
        let view = channel.view();
        let streamer = &view.streamer;
        let match_id = view.match_id().unwrap_or(match_id);
        let name = |key: &str| display_name(key).map_or_else(|| key.to_owned(), Into::into);
        let (old, new_name) = (name(old), name(new));
        // A failure is already logged.
        let Ok(opened) = self.open_prediction(streamer, &new_name, match_id).await else {
            return;
        };
        if let Some(refunded) = refunded {
            self.replace_prediction(refunded, opened.as_deref(), Some(new)).await;
        }
        if streamer.is_on("tellChatBets") {
            let options = json!({
                "emote": "Okayeg 👍", "emote2": "peepoGamble", "newHeroName": new_name,
                "oldHeroName": old
            });
            self.say(streamer, Gate::None, self.t(streamer, "bets.remade", options));
        }
        let fields = json!({
            "event": "open_bets", "newHeroName": new_name, "oldHeroName": old,
            "user": streamer.token
        });
        log::info("[BETS] remade bets", fields);
    }

    fn on_pause(self: &Arc<Self>, channel: &Channel, streamer: &Streamer, data: &Value) {
        if !streamer.settings.chatter_is_on("pause", streamer.subscription.as_ref()) {
            return;
        }
        // The overlay stops its timers.
        self.overlays.send(&channel.token, "paused", data);
        if data == true {
            let text = self.t(streamer, "chatters.pause", json!({ "emote": "PauseChamp" }));
            self.say(streamer, Gate::Chatter("pause"), text);
        }
    }

    async fn on_winner(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        view: &View,
        data: &Value,
    ) -> Result<(), Error> {
        // Coming back to a running match sets the winner to "none".
        let Some(winner) = data.as_str().and_then(Team::parse) else {
            return Ok(());
        };
        let fields = json!({ "channel": view.streamer.name, "winningTeam": winner.as_str() });
        log::info("Map win team", fields);
        // After an outage Redis can still hold the match before, which this team did not win.
        let tracked = self.store.get(&channel.key("matchId")).await?;
        if tracked.is_none() || tracked.as_deref() == view.match_id() {
            self.close_bets(channel, Some(winner), None).await;
        }
        Ok(())
    }

    async fn on_death(
        self: &Arc<Self>,
        channel: &Channel,
        view: &View,
        packet: &Object,
        data: &Value,
    ) -> Result<(), Error> {
        if data.as_f64().unwrap_or_default() == 0.0 {
            return Ok(());
        }
        let streamer = &view.streamer;
        let hero = self.hero_name(channel, view).await?.unwrap_or_default();
        if let Some(team) = self.playing_team(channel, view).await? {
            let score = |team: Team| {
                let key = format!("{}_score", team.as_str());
                view.get(&["map", &key]).and_then(Value::as_f64)
            };
            if (score(team), score(team.other())) == (Some(0.0), Some(1.0)) {
                let options = json!({ "emote": "PepeLaugh", "heroName": hero });
                let text = self.t(streamer, "chatters.firstBloodDeath", options);
                self.say(streamer, Gate::Chatter("firstBloodDeath"), text);
            }
        }
        let items = unused_items(packet);
        if !items.is_empty() {
            let options =
                json!({ "emote": "ICANT", "heroName": hero, "itemNames": items.join(", ") });
            let text = self.t(streamer, "chatters.died", options);
            self.say(streamer, Gate::Chatter("passiveDeath"), text);
        }
        Ok(())
    }

    async fn on_streak(
        self: &Arc<Self>,
        channel: &Channel,
        view: &View,
        data: &Value,
    ) -> Result<(), Error> {
        let streak = data.as_f64().unwrap_or_default();
        let before = view.get(&["previously", "player", "kill_streak"]).and_then(Value::as_f64);
        let lost = before.filter(|before| *before >= 3.0 && streak == 0.0);
        if lost.is_none() && streak <= 3.0 {
            return Ok(());
        }
        let hero = self.hero_name(channel, view).await?.unwrap_or_else(|| "We".to_owned());
        if let Some(task) = channel.update(|state| state.game.tasks.kill_streak.take()) {
            self.queue.cancel(task);
        }
        let streamer = Arc::clone(&view.streamer);
        let gate = Gate::Chatter("killstreak");
        let (key, count, emote) = match lost {
            Some(before) => ("killstreak.lost", before, "BibleThump"),
            None => ("killstreak.won", streak, "POGGIES"),
        };
        let options = json!({ "count": count, "emote": emote, "heroName": hero });
        let text = self.t(&streamer, key, options);
        if lost.is_some() {
            self.say(&streamer, gate, text);
            return Ok(());
        }
        let app = Arc::clone(self);
        let task = self.queue.add(COLLECT_FOR, async move { app.say(&streamer, gate, text) });
        channel.update(|state| state.game.tasks.kill_streak = Some(task));
        Ok(())
    }

    async fn clear_aegis(&self, channel: &Channel) -> Result<(), Error> {
        self.store.delete(&[channel.key("aegis")]).await?;
        self.overlays.send(&channel.token, "aegis-picked-up", &json!({}));
        Ok(())
    }

    /// The streamer died, maybe with the Aegis.
    async fn on_alive(&self, channel: &Channel, data: &Value) -> Result<(), Error> {
        if data == true {
            return Ok(());
        }
        let aegis = self.store.get_json(&channel.key("aegis")).await?;
        let holder = aegis.as_ref().and_then(|aegis| aegis["playerId"].as_i64());
        if holder.is_some() && holder == self.hero_slot(channel).await? {
            self.clear_aegis(channel).await?;
        }
        Ok(())
    }

    /// The streamer killed someone, maybe the holder of the Aegis.
    async fn on_kills(&self, channel: &Channel, data: &Value) -> Result<(), Error> {
        let aegis = self.store.get_json(&channel.key("aegis")).await?;
        let aegis = aegis.as_ref().and_then(Aegis::from_json);
        if aegis.is_some_and(|aegis| aegis.holder_was_killed(data)) {
            self.clear_aegis(channel).await?;
        }
        Ok(())
    }

    async fn on_aegis_denied(self: &Arc<Self>, view: &View, event: &Value) -> Result<(), Error> {
        let Some(player) = index(event, "player_id") else {
            return Ok(());
        };
        let streamer = &view.streamer;
        let roster = self.roster(view).await?;
        let mut options = json!({ "emote": "ICANT" });
        let key = match roster.event_hero(player, streamer.is_high_mmr()) {
            Some(hero) => {
                options["heroName"] = hero.into();
                "aegis.denied"
            }
            None => "aegis.deniedUnknown",
        };
        self.say(streamer, Gate::Chatter("roshDeny"), self.t(streamer, key, options));
        Ok(())
    }

    async fn on_aegis(
        self: &Arc<Self>,
        channel: &Channel,
        view: &View,
        packet: &Object,
        event: &Value,
    ) -> Result<(), Error> {
        let streamer = &view.streamer;
        let roster = self.roster(view).await?;
        let now = Timestamp::now().as_millisecond();
        let aegis = Aegis::picked_up(packet, event, &roster, streamer.is_high_mmr(), now);
        let Some(mut aegis) = aegis else {
            return Ok(());
        };
        self.store.set_json(&channel.key("aegis"), &aegis.to_json()).await?;
        aegis.refresh(now);
        let text = aegis.message(&self.translations(), &streamer.locale);
        self.say(streamer, Gate::Chatter("roshPickup"), text);
        self.send_aegis(channel, aegis);
        Ok(())
    }

    async fn on_roshan(
        self: &Arc<Self>,
        channel: &Channel,
        view: &View,
        packet: &Object,
        event: &Value,
    ) -> Result<(), Error> {
        let streamer = &view.streamer;
        let is_turbo = self.is_turbo(channel).await?;
        let key = channel.key("roshan");
        let stored = self.store.get_json(&key).await?;
        let kills = stored.and_then(|roshan| roshan["count"].as_u64()).unwrap_or_default();
        let now = Timestamp::now().as_millisecond();
        let mut roshan = Roshan::killed(packet, event, kills, is_turbo, now);
        self.store.set_json(&key, &roshan.to_json()).await?;
        roshan.refresh(now);
        let text = roshan.message(&self.translations(), &streamer.locale);
        self.say(streamer, Gate::Chatter("roshanKilled"), text);
        self.send_roshan(channel, roshan);
        Ok(())
    }

    pub(crate) fn send_aegis(&self, channel: &Channel, mut aegis: Aegis) {
        aegis.refresh(Timestamp::now().as_millisecond());
        if aegis.seconds > 0.0 && channel.view().streamer.is_on("aegis") {
            self.overlays.send(&channel.token, "aegis-picked-up", &aegis.overlay_json());
        }
    }

    pub(crate) fn send_roshan(&self, channel: &Channel, mut roshan: Roshan) {
        roshan.refresh(Timestamp::now().as_millisecond());
        if channel.view().streamer.is_on("rosh") {
            self.overlays.send(&channel.token, "roshan-killed", &roshan.to_json());
        }
    }

    async fn on_tip(
        self: &Arc<Self>,
        channel: &Channel,
        view: &View,
        event: &Value,
    ) -> Result<(), Error> {
        let players = (index(event, "sender_player_id"), index(event, "receiver_player_id"));
        let (Some(sender), Some(receiver)) = players else {
            return Ok(());
        };
        let streamer = &view.streamer;
        let roster = self.roster(view).await?;
        let own = self.hero_slot(channel).await?;
        let is_own = |player| own == i64::try_from(roster.event_index(player)).ok();
        for (is_shown, other, key, emote) in [
            (is_own(receiver), sender, "tip.from", "ICANT"),
            (is_own(sender), receiver, "tip.to", "PepeLaugh"),
        ] {
            if !is_shown {
                continue;
            }
            let text = match roster.event_hero(other, streamer.is_high_mmr()) {
                Some(hero) => self.t(streamer, key, json!({ "emote": emote, "heroName": hero })),
                None => self.t(streamer, &format!("{key}Unknown"), json!({ "emote": emote })),
            };
            self.say(streamer, Gate::Chatter("tip"), text);
        }
        Ok(())
    }

    async fn on_bounty(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        view: &View,
        event: &Value,
    ) -> Result<(), Error> {
        let clock = view.get(&["map", "clock_time"]).and_then(Value::as_f64);
        let Some(player) = index(event, "player_id")
            .filter(|_| clock.is_none_or(|clock| clock <= FIRST_RUNES_UNTIL))
        else {
            return Ok(());
        };
        let team = self.playing_team(channel, view).await?;
        if team.map(Team::as_str) != event["team"].as_str() {
            return Ok(());
        }
        let roster = self.roster(view).await?;
        let index = roster.event_index(player);
        let hero = roster.players.get(index).and_then(|player| player.hero_id);
        // Without the hero there is only the slot, which can belong to someone else.
        let is_known =
            hero.is_some() && roster.event_hero(player, view.streamer.is_high_mmr()).is_some();
        let Some(hero) = hero.filter(|_| is_known).and_then(|id| name_or_color(id, Some(index)))
        else {
            return Ok(());
        };
        let value = event["bounty_value"].as_f64().unwrap_or_default();
        let (app, own) = (Arc::clone(self), Arc::clone(channel));
        let task = self.queue.add(COLLECT_FOR, async move { app.thank_for_runes(&own, value) });
        let replaced = channel.update(|state| {
            state.game.bounty_heroes.push(hero);
            state.game.tasks.bounties.replace(task)
        });
        if let Some(replaced) = replaced {
            self.queue.cancel(replaced);
        }
        Ok(())
    }

    fn thank_for_runes(self: &Arc<Self>, channel: &Channel, value: f64) {
        let heroes = channel.update(|state| {
            state.game.tasks.bounties = None;
            std::mem::take(&mut state.game.bounty_heroes)
        });
        let streamer = channel.view().streamer;
        let options = json!({
            "bountyValue": value * heroes.len() as f64, "emote": "EZ Clap",
            "emote2": "SeemsGood", "heroNames": list_heroes(&heroes),
            "totalBounties": heroes.len()
        });
        let text = self.t(&streamer, "bounties.pickup", options);
        self.say(&streamer, Gate::Chatter("bounties"), text);
    }

    /// Dota's own announcements. Only a teammate's smoke is of interest.
    async fn on_announcement(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        view: &View,
        event: &Value,
    ) -> Result<(), Error> {
        let data: Value =
            event["data"].as_str().and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
        let Some(player) =
            data["playerid1"].as_i64().filter(|_| data["type"] == "CHAT_MESSAGE_SMOKE_ACTIVATED")
        else {
            return Ok(());
        };
        // Never tell about the other team's smoke.
        let team = if player <= 4 { Team::Radiant } else { Team::Dire };
        if view.text(&["player", "team_name"]) != Some(team.as_str())
            || self.hero_slot(channel).await? == Some(player)
        {
            return Ok(());
        }
        let (app, channel) = (Arc::clone(self), Arc::clone(channel));
        self.queue.add(SMOKE_SETTLES_AFTER, async move {
            let view = channel.view();
            let streamer = &view.streamer;
            let is_dead = view.get(&["hero", "alive"]).is_some_and(|alive| alive == false);
            let is_smoked = view.get(&["hero", "smoked"]).is_some_and(|smoked| smoked == true);
            let is_left_out = view.online
                && view.is_playing(app.config.is_dev)
                && is_enabled(streamer, "smokeActivated")
                && !is_dead
                && !is_smoked;
            if is_left_out {
                let options = json!({ "emote": "HAH" });
                let text = app.t(streamer, "chatters.smokeWithoutYou", options);
                app.say(streamer, Gate::None, text);
            }
        });
        Ok(())
    }

    async fn on_chat(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        view: &View,
        event: &Value,
    ) -> Result<(), Error> {
        let (Some(translator), Some(player), Some(text)) =
            (&self.translator, event["player_id"].as_i64(), event["message"].as_str())
        else {
            return Ok(());
        };
        let prepared = translator.prepare(&view.streamer, text, &self.moderator).await;
        let Some((text, target)) = prepared else {
            return Ok(());
        };
        let is_first = channel.update(|state| {
            let waiting = &mut state.game.talk.waiting;
            waiting.push((player, text));
            waiting.len() == 1
        });
        if is_first {
            // Players split one sentence over several lines.
            sleep(TRANSLATE_AFTER).await;
            self.translate_chat(channel, target).await?;
        }
        Ok(())
    }

    async fn translate_chat(&self, channel: &Channel, target: Target) -> Result<(), Error> {
        let Some(translator) = &self.translator else {
            return Ok(());
        };
        let now = Instant::now();
        let messages = channel.update(|state| {
            let talk = &mut state.game.talk;
            let lines = std::mem::take(&mut talk.waiting);
            talk.earlier.retain(|(_, at)| now - *at < EARLIER_CHAT_FOR);
            let earlier: Vec<_> = talk.earlier.iter().map(|(text, _)| text.clone()).collect();
            let messages = merge_lines(&lines, &earlier);
            talk.earlier.extend(messages.iter().map(|message| (message.text.clone(), now)));
            messages
        });
        let view = channel.view();
        let streamer = &view.streamer;
        let players = self.roster(&view).await?.players;
        let heroes: Vec<_> = players
            .iter()
            .filter_map(|player| Some(by_id(player.hero_id?)?.name.as_str()))
            .collect();
        let translated = translator.translate(&messages, &heroes, target, &self.moderator).await;
        let i18n = self.translations();
        let parts: Vec<_> = translated
            .iter()
            .filter(|line| !line.text.is_empty())
            .map(|line| {
                let speaker = speaker_label(&i18n, streamer, &players, line.player_id);
                format!("{speaker}: {}", line.text)
            })
            .collect();
        if parts.is_empty() {
            return Ok(());
        }
        let text = parts.join(translation::SEPARATOR);
        if target.on_overlay {
            let now = Timestamp::now().as_millisecond();
            let message = json!({ "message": text, "timestamp": now });
            self.overlays.send(&channel.token, "chatMessage", &message);
        }
        if target.in_chat {
            let lines = chat_lines(&i18n, &streamer.locale, &text);
            self.reply(streamer, Default::default(), &lines);
        }
        Ok(())
    }
}

/// Items the streamer could have used before dying.
fn unused_items(packet: &Object) -> Vec<&'static str> {
    let was = |state: &str| {
        get(packet, &["previously", "hero", state]).is_some_and(|value| value == true)
    };
    if ["muted", "hexed", "stunned"].into_iter().any(was) {
        return Vec::new();
    }
    let number = |value: &Value| value.as_f64().unwrap_or_default();
    let names = SAVING_ITEMS.map(|(name, ..)| name);
    find_items(packet, &names, false)
        .into_iter()
        .filter(|item| item["can_cast"] == true && number(&item["cooldown"]) <= 0.0)
        .filter_map(|item| {
            let (_, title, needs_charges) =
                SAVING_ITEMS.iter().find(|(name, ..)| item["name"] == *name)?;
            (!needs_charges || number(&item["charges"]) >= 10.0).then_some(*title)
        })
        .collect()
}

/// Such as `2x Lina, Axe, and Pudge`.
fn list_heroes(heroes: &[&str]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for hero in heroes {
        match counts.iter_mut().find(|(name, _)| name == hero) {
            Some((_, count)) => *count += 1,
            None => counts.push((hero, 1)),
        }
    }
    let names: Vec<_> = counts
        .into_iter()
        .map(|(name, count)| if count > 1 { format!("{count}x {name}") } else { name.to_owned() })
        .collect();
    match names.as_slice() {
        [first, second] => format!("{first} and {second}"),
        [others @ .., last] if others.len() > 1 => format!("{}, and {last}", others.join(", ")),
        _ => names.concat(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_heroes_like_a_sentence() {
        assert_eq!(list_heroes(&["Lina"]), "Lina");
        assert_eq!(list_heroes(&["Lina", "Lina"]), "2x Lina");
        assert_eq!(list_heroes(&["Lina", "Axe", "Lina"]), "2x Lina and Axe");
        assert_eq!(list_heroes(&["Lina", "Axe", "Pudge"]), "Lina, Axe, and Pudge");
    }

    fn packet(item: Value, before: Value) -> Object {
        let mut items = Object::new();
        for slot in 0..17 {
            items.insert(format!("slot{slot}"), json!({ "name": "empty" }));
        }
        items["slot2"] = item;
        let packet = json!({ "items": items, "previously": { "hero": before } });
        packet.as_object().unwrap().clone()
    }

    #[test]
    fn names_only_items_that_would_have_helped() {
        let wand = |charges: u32, cooldown: u32| {
            json!({
                "can_cast": true, "charges": charges, "cooldown": cooldown,
                "name": "item_magic_wand"
            })
        };
        let free = json!({});
        assert_eq!(unused_items(&packet(wand(10, 0), free.clone())), ["magic wand"]);
        assert!(unused_items(&packet(wand(9, 0), free.clone())).is_empty());
        assert!(unused_items(&packet(wand(10, 4), free.clone())).is_empty());
        assert!(unused_items(&packet(wand(10, 0), json!({ "stunned": true }))).is_empty());
        let cheese = json!({ "can_cast": true, "cooldown": 0, "name": "item_cheese" });
        assert_eq!(unused_items(&packet(cheese, free)), ["cheese"]);
    }
}
