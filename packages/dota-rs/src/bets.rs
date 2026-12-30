//! Opens a Twitch prediction for each match and closes it with the result. Port of the betting
//! half of `gsi-handler.ts`.
//!
//! Redis remembers which match has a bet, so that a restart neither opens nor closes one twice.
//! While Redis is away nothing is opened or closed. The next packet after the outage tries again.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::{database, log, time, twitch};
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::time::sleep;

use crate::app::App;
use crate::channel::{Channel, View};
use crate::error::Error;
use crate::heroes;
use crate::mmr::MmrChange;
use crate::packet::{get, to_number};
use crate::ranks::Rank;
use crate::record::{PARTY_MMR, RANKED, SOLO_MMR};
use crate::snapshot::Snapshot;
use crate::streamer::Gate;
use crate::unresolved::{mark_reminded, Unresolved};
use crate::verification::read_match_id;

/// Other streamers load into the match a little later.
const ANNOUNCE_STREAMERS_AFTER: Duration = Duration::from_secs(90);
const EXIT_CHECKS: u32 = 5;
const EXIT_CHECK_EVERY: Duration = Duration::from_secs(30);
/// Long enough for a restart of the Steam service.
const VALVE_TIMEOUT: Duration = Duration::from_secs(60);
const ALL_PICK: f64 = 22.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Team {
    Radiant,
    Dire,
}

impl Team {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "radiant" => Some(Self::Radiant),
            "dire" => Some(Self::Dire),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Radiant => "radiant",
            Self::Dire => "dire",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Radiant => Self::Dire,
            Self::Dire => Self::Radiant,
        }
    }
}

/// A match to open a bet for. Copied from the packet, which can be gone after the stream delay.
struct Opening {
    match_id: String,
    hero: String,
    team: String,
}

impl Opening {
    fn read(view: &View) -> Option<Self> {
        let is_running = view.text(&["player", "activity"]) == Some("playing")
            && view.text(&["map", "win_team"]) == Some("none");
        let match_id = view.match_id().filter(|id| is_running && *id != "0")?;
        Some(Self {
            match_id: match_id.to_owned(),
            hero: view.text(&["hero", "name"])?.to_owned(),
            team: view.text(&["player", "team_name"]).unwrap_or_default().to_owned(),
        })
    }
}

/// What is stored about a finished match.
struct Finished<'a> {
    match_id: &'a str,
    won: bool,
    team: Team,
    hero: Option<String>,
    slot: Option<f64>,
    lobby_type: f64,
    game_mode: f64,
    /// Radiant and Dire.
    scores: [Option<f64>; 2],
    /// Kills, deaths and assists.
    kda: [Option<f64>; 3],
}

/// Conditions for one match of one user.
struct Row([String; 2]);

impl Row {
    fn new(channel: &Channel, match_id: &str) -> Self {
        Self([format!("eq.{match_id}"), format!("eq.{}", channel.token)])
    }

    fn with<'a>(&'a self, others: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        let Self([match_id, user]) = self;
        [&[("matchId", match_id.as_str()), ("userId", user.as_str())], others].concat()
    }
}

/// These numbers never fall during a match, so a lower one is a cleared packet or answer.
fn highest(one: Option<f64>, other: Option<f64>) -> Option<f64> {
    one.into_iter().chain(other).reduce(f64::max)
}

fn number(value: Option<f64>) -> Value {
    value.map(to_number).unwrap_or_default()
}

impl App {
    /// `stored` is the match ID in Redis when this packet arrived.
    pub(crate) async fn open_bets(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        stored: Option<&str>,
    ) -> Result<(), Error> {
        let view = channel.view();
        let Some(opening) = Opening::read(&view) else {
            return Ok(());
        };
        if channel.update(|state| state.game.opening) {
            return Ok(());
        }
        if let Some(stored) = stored {
            if !stored.is_empty() && stored != opening.match_id {
                self.expire_pending(&view, stored, &opening.match_id).await?;
                let fields = json!({
                    "gsiMatchId": opening.match_id, "name": view.streamer.name,
                    "playingMatchId": stored, "steam32Id": view.streamer.steam_id,
                    "steamFromGSI": view.text(&["player", "steamid"]), "token": &*channel.token
                });
                let message = "[BETS] openBets resetClientState because stuck on old match id";
                log::info(message, fields);
                self.reset_match(channel).await;
            }
            return Ok(());
        }
        // Another packet may have come this far while this one waited for Redis.
        if channel.update(|state| std::mem::replace(&mut state.game.opening, true)) {
            return Ok(());
        }
        if self.track_match(channel, &view, &opening).await {
            let (app, own) = (Arc::clone(self), Arc::clone(channel));
            let delay = view.streamer.chat_delay(self.config.is_dev);
            let task = self.queue.add(delay, async move { app.open_bet(&own, &opening).await });
            channel.update(|state| state.game.tasks.open_bet = Some(task));
        } else {
            channel.update(|state| state.game.opening = false);
        }
        Ok(())
    }

    /// Writes the match to Redis. Returns whether it still needs a bet.
    async fn track_match(&self, channel: &Channel, view: &View, opening: &Opening) -> bool {
        let Opening { match_id, hero, team } = opening;
        let fields = json!({ "hero": hero, "matchId": match_id, "name": view.streamer.name });
        log::info("[BETS] Begin opening bets", fields);
        let row = Row::new(channel, match_id);
        let query = row.with(&[("won", "is.null"), ("select", "id,myTeam")]);
        let existing = match self.database.select("matches", &query).await {
            Ok(rows) => rows.into_iter().next(),
            Err(error) => {
                // Without an answer there could already be a bet. Try the next packet.
                let fields = json!({ "error": error.to_string(), "name": view.streamer.name });
                log::warn("[BETS] Could not check for an existing bet", fields);
                return false;
            }
        };
        let team = existing.as_ref().and_then(|row| row["myTeam"].as_str()).unwrap_or(team);
        let stored = [
            (channel.key("playingTeam"), team),
            (channel.key("playingHero"), hero.as_str()),
            (channel.key("matchId"), match_id.as_str()),
        ];
        if let Err(error) = self.store.set_all(&stored).await {
            let fields = json!({
                "client": view.streamer.name, "error": error.to_string(), "matchId": match_id,
                "token": &*channel.token
            });
            log::error("Error while saving data to Redis:", fields);
            return false;
        }
        if let Some(existing) = existing {
            log::info("[BETS] Found a bet in the database", json!({ "id": existing["id"] }));
            return false;
        }
        view.online
    }

    async fn open_bet(self: &Arc<Self>, channel: &Arc<Channel>, opening: &Opening) {
        let Opening { match_id, hero, team } = opening;
        channel.update(|state| state.game.tasks.open_bet = None);
        let streamer = channel.view().streamer;
        let mut fields = json!({ "channel": streamer.name, "matchId": match_id });
        let Some(hero_name) = heroes::display_name(hero) else {
            fields["heroName"] = json!(hero);
            log::error("[BETS] Captured heroName did not resolve via getHero", fields);
            let keys = ["matchId", "playingTeam", "playingHero"].map(|name| channel.key(name));
            if let Err(error) = self.store.delete(&keys).await {
                let fields = json!({ "error": error.to_string() });
                log::error("[BETS] Error clearing redis on openTheBet abort", fields);
            }
            channel.update(|state| state.game.opening = false);
            return;
        };
        if heroes::id_by_key(hero).is_none() {
            let mut fields = fields.clone();
            fields["heroName"] = json!(hero);
            fields["fallbackName"] = json!(hero_name);
            let message = "[BETS] Hero not found in dotaconstants; using fallback display name";
            log::warn(message, fields);
        }
        let wants_bets = streamer.is_on("bets");
        let opened = if wants_bets {
            // The marker names what is on screen now, like in Node.
            let shown = channel.view();
            let shown = shown.match_id().unwrap_or(match_id);
            self.open_prediction(&streamer, &hero_name, shown).await
        } else {
            Ok(None)
        };
        match &opened {
            Ok(_) => {}
            Err(twitch::Error::PredictionActive) => {
                let message = "[BETS] Twitch prediction already active; tracking match only";
                log::info(message, fields);
            }
            Err(error) => {
                fields["e"] = error.to_string().into();
                log::error("[BETS] Error opening twitch bet", fields);
            }
        }
        channel.update(|state| state.game.opening = false);

        // Also without a prediction, because the match counts for the record.
        let row = json!({
            "hero_name": hero, "matchId": match_id, "myTeam": team,
            "predictionId": opened.as_ref().ok().and_then(Option::as_ref),
            "steam32Id": streamer.steam_id, "userId": streamer.token
        });
        if let Err(error) = self.database.insert("matches", &row).await {
            let fields = json!({ "error": error.to_string(), "matchId": match_id });
            log::error("[BETS] Could not store the match", fields);
        }
        if streamer.is_on("streamersAnnounce") {
            let (app, channel, match_id) =
                (Arc::clone(self), Arc::clone(channel), match_id.clone());
            self.queue.add(ANNOUNCE_STREAMERS_AFTER, async move {
                app.announce_streamers(&channel, &match_id).await;
            });
        }
        if wants_bets && opened.is_ok() {
            let text = self.t(&streamer, "bets.open", json!({ "emote": "peepoGamble" }));
            self.say_now(&streamer, Gate::Setting("tellChatBets"), &text);
            let fields = json!({
                "event": "open_bets", "matchId": match_id, "player_team": team,
                "user": streamer.token
            });
            log::info("[BETS] open bets", fields);
        }
    }

    /// Refunds the bet of a match that moderators never gave a result.
    async fn expire_pending(
        self: &Arc<Self>,
        view: &View,
        old_match: &str,
        new_match: &str,
    ) -> Result<(), Error> {
        let streamer = &view.streamer;
        let key = format!("{}:pendingManualResolution", streamer.token);
        let pending = self.store.get(&key).await?.unwrap_or_default();
        let pending: Value = serde_json::from_str(&pending).unwrap_or_default();
        if pending["matchId"] != old_match {
            return Ok(());
        }
        let fields =
            json!({ "name": streamer.name, "newMatchId": new_match, "oldMatchId": old_match });
        log::info("[BETS] Expiring pending manual resolution - new match joined", fields);
        if !streamer.is_on("bets") {
            return Ok(());
        }
        let prediction = self.open_prediction_of(&streamer.token, old_match).await;
        let Ok(Some(prediction_id)) = prediction else {
            return Ok(());
        };
        self.refund(&streamer.twitch_id, &prediction_id).await;
        if view.online && streamer.is_on("tellChatBets") {
            let options = json!({ "emote": "FeelsBadMan" });
            self.say(
                streamer,
                Gate::None,
                self.t(streamer, "bets.manualResolutionExpired", options),
            );
        }
        Ok(())
    }

    /// The prediction ID of a match without a result.
    pub(crate) async fn open_prediction_of(
        &self,
        token: &str,
        match_id: &str,
    ) -> Result<Option<String>, database::Error> {
        let (user, id) = (format!("eq.{token}"), format!("eq.{match_id}"));
        let query = [
            ("matchId", id.as_str()),
            ("userId", user.as_str()),
            ("won", "is.null"),
            ("select", "predictionId"),
        ];
        let rows = self.database.select("matches", &query).await?;
        let id = rows.first().and_then(|row| row["predictionId"].as_str());
        Ok(id.filter(|id| !id.is_empty()).map(str::to_owned))
    }

    /// Stores the result of the tracked match, changes MMR and closes the prediction. Without a
    /// winner it is taken from the latest packet or asked from Steam. `valve` is Steam's answer to
    /// `getMatchMinimalDetails`, if there is one.
    pub async fn close_bets(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        winner: Option<Team>,
        valve: Option<&Value>,
    ) {
        let is_running = channel.update(|state| {
            state.game.retry_ending = false;
            std::mem::replace(&mut state.game.ending, true)
        });
        if is_running {
            return;
        }
        if let Err(error) = self.close_match(channel, winner, valve).await {
            let name = &channel.view().streamer.name;
            let fields = json!({ "error": error.to_string(), "name": name });
            log::error("Error closing bets", fields);
            channel.update(|state| state.game.retry_ending = true);
        }
        channel.update(|state| state.game.ending = false);
    }

    async fn close_match(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        winner: Option<Team>,
        valve: Option<&Value>,
    ) -> Result<(), Error> {
        let valve = valve.map_or(&Value::Null, |answer| &answer["matches"][0]);
        let tracked = self.store.get(&channel.key("matchId")).await?;
        let match_id = tracked.or_else(|| read_match_id(&valve["match_id"]));
        let Some(match_id) = match_id.filter(|id| !matches!(id.as_str(), "" | "0" | "1")) else {
            self.reset_match(channel).await;
            return Ok(());
        };
        if channel.update(|state| state.game.opening) {
            return Ok(());
        }
        let view = channel.view();
        let streamer = &view.streamer;
        let is_current = view.match_id() == Some(match_id.as_str());
        // Dota can lose the packet in which the winner appears. Later ones still have it.
        let from_packet =
            || view.text(&["map", "win_team"]).filter(|_| is_current).and_then(Team::parse);
        let Some(winner) = winner.or_else(from_packet) else {
            self.start_exit_check(channel, match_id);
            return Ok(());
        };

        let account = view
            .get(&["player", "accountid"])
            .and_then(|id| id.as_f64().or_else(|| id.as_str()?.parse().ok()));
        let players = valve["players"].as_array().map(Vec::as_slice).unwrap_or_default();
        let player = players
            .iter()
            .find(|player| account.is_some() && player["account_id"].as_f64() == account)
            .unwrap_or(&Value::Null);
        let team = match player["team_number"].as_u64() {
            Some(0) => Some(Team::Radiant),
            Some(1) => Some(Team::Dire),
            Some(_) => None,
            None => {
                let stored = self.store.get(&channel.key("playingTeam")).await?;
                stored
                    .as_deref()
                    .and_then(Team::parse)
                    .or_else(|| view.text(&["player", "team_name"]).and_then(Team::parse))
            }
        };
        let Some(team) = team else {
            let fields = json!({ "channel": streamer.name, "matchId": match_id });
            let message = "[BETS] trying to end bets but did not find localWinner or myTeam";
            log::error(message, fields);
            return Ok(());
        };
        let won = team == winner;
        let fields = json!({
            "channel": streamer.name, "localWinner": winner.as_str(), "myTeam": team.as_str(),
            "playingMatchId": match_id, "won": won
        });
        log::info("[BETS] end bets won data", fields);

        let live = |part: &str, key: &str| view.get(&[part, key]).and_then(Value::as_f64);
        let has_score = ["radiant_score", "dire_score"]
            .iter()
            .any(|key| live("map", key).is_some_and(|score| score != 0.0));
        // Custom lobbies have a match ID, but Valve records nothing. After an early exit the
        // packet can already show the next match, which also starts at 0-0.
        if !has_score && is_current {
            self.not_scored(channel, &match_id).await;
            return Ok(());
        }

        let read = |key: &str| {
            let key = format!("{match_id}:{}:{key}", channel.token);
            async move { self.store.get_number(&key).await }
        };
        let hero = match player["hero_id"].as_u64().and_then(|id| id.try_into().ok()) {
            Some(id) if heroes::by_id(id).is_some() => {
                heroes::by_id(id).map(|hero| hero.key.clone())
            }
            _ => self.store.get(&channel.key("playingHero")).await?,
        };
        let slot = match player["player_slot"].as_f64() {
            Some(slot) => Some(slot),
            None => self.store.get_number(&channel.key("playingHeroSlot")).await?,
        };
        let finished = Finished {
            match_id: &match_id,
            won,
            team,
            hero,
            slot,
            // Unranked is 0. Without an answer the match is most likely ranked.
            lobby_type: read("lobbyType").await?.unwrap_or(RANKED as f64),
            game_mode: read("gameMode").await?.unwrap_or(ALL_PICK),
            scores: ["radiant_score", "dire_score"]
                .map(|key| highest(valve[key].as_f64(), live("map", key))),
            kda: ["kills", "deaths", "assists"]
                .map(|key| highest(player[key].as_f64(), live("player", key))),
        };
        let was_closed = channel.update(|state| {
            let last = state.game.closed_match.replace(match_id.clone());
            last.as_deref() == Some(match_id.as_str())
        });
        if was_closed {
            return Ok(());
        }
        self.store_result(channel, &finished).await;
        self.store_standing(channel).await;

        let prediction = if streamer.is_on("bets") {
            self.stored_prediction(channel, &match_id).await
        } else {
            None
        };
        let delay = streamer.chat_delay(self.config.is_dev);
        let (app, channel) = (Arc::clone(self), Arc::clone(channel));
        self.queue.add(delay, async move {
            let streamer = channel.view().streamer;
            let key = if won { "bets.won" } else { "bets.lost" };
            let text = app.t(&streamer, key, json!({ "emote": "Happi" }));
            app.say_now(&streamer, Gate::Chatter("matchOutcome"), &text);
            if let Some(prediction) = prediction {
                app.close_prediction(&streamer, &prediction, &match_id, won).await;
                let fields = json!({
                    "didWin": won, "event": "end_bets", "matchId": match_id,
                    "name": streamer.name, "player_team": team.as_str(),
                    "winning_team": winner.as_str()
                });
                log::info("[BETS] end bets", fields);
            }
            app.reset_match(&channel).await;
        });
        Ok(())
    }

    /// Failures are logged, because the prediction still has to be closed.
    async fn store_result(self: &Arc<Self>, channel: &Arc<Channel>, finished: &Finished<'_>) {
        let streamer = channel.view().streamer;
        // Node leaves out the subscription here, which switches this off for everyone.
        let is_party = streamer.settings.is_on("onlyParty", None);
        let [radiant, dire] = finished.scores.map(number);
        let [kills, deaths, assists] = finished.kda.map(number);
        let changes = json!({
            "dire_score": dire, "game_mode": to_number(finished.game_mode),
            "hero_name": finished.hero, "hero_slot": number(finished.slot), "is_party": is_party,
            "kda": { "assists": assists, "deaths": deaths, "kills": kills },
            "lobby_type": to_number(finished.lobby_type), "myTeam": finished.team.as_str(),
            "radiant_score": radiant, "updated_at": time::iso(Timestamp::now()),
            "won": finished.won
        });
        let row = Row::new(channel, finished.match_id);
        let query = row.with(&[("won", "is.null"), ("select", "id")]);
        let is_stored = match self.database.update("matches", &query, &changes).await {
            Ok(rows) => !rows.is_empty(),
            Err(error) => {
                let fields = json!({ "error": error.to_string(), "matchId": finished.match_id });
                log::error("[BETS] Could not store the result", fields);
                false
            }
        };
        self.send_record(channel, false);
        // Whoever stored a result before also changed MMR. That can be this service, if it was
        // restarted before the prediction was paid out.
        if !is_stored {
            let query = row.with(&[("won", "not.is.null"), ("select", "id")]);
            let rows = self.database.select("matches", &query).await.unwrap_or_default();
            if !rows.is_empty() {
                return;
            }
        }

        let fields = json!({ "matchId": finished.match_id, "name": streamer.name });
        if finished.lobby_type != RANKED as f64 {
            log::info("[MMR] Not ranked game, wont update mmr", fields);
            return;
        }
        if streamer.steam_id.is_none() {
            log::info("[MMR] Did not find steam32Id, wont update mmr", fields);
            return;
        }
        if !streamer.is_on("mmr-tracker") {
            return;
        }
        let size = if is_party { PARTY_MMR } else { SOLO_MMR };
        let change = MmrChange {
            token: &streamer.token,
            steam_id: streamer.steam_id,
            current: streamer.mmr,
            new: streamer.mmr + if finished.won { size } else { -size },
            force: false,
            tell_chat: false,
        };
        if let Err(error) = self.update_mmr(change).await {
            let fields = json!({ "error": error.to_string(), "matchId": finished.match_id });
            log::error("[MMR] Could not store the new MMR", fields);
        }
    }

    /// Asks Steam for the place on the leaderboard after a match.
    async fn store_standing(&self, channel: &Channel) {
        let streamer = channel.view().streamer;
        let Some(steam_id) = streamer.steam_id else {
            return;
        };
        let rank = self.rank(streamer.mmr, Some(steam_id), true).await;
        // A failed lookup keeps the stored place.
        let Ok(Some(Rank::Immortal { standing, lookup_failed: false, .. })) = rank else {
            return;
        };
        let account = format!("eq.{steam_id}");
        let query = [("steam32Id", account.as_str()), ("select", "id")];
        let changes = json!({
            "leaderboard_rank": number(standing), "updated_at": time::iso(Timestamp::now())
        });
        if let Err(error) = self.database.update("steam_accounts", &query, &changes).await {
            let fields = json!({ "error": error.to_string() });
            log::error("[MMR] Could not store the leaderboard rank", fields);
        }
    }

    async fn stored_prediction(&self, channel: &Channel, match_id: &str) -> Option<String> {
        let row = Row::new(channel, match_id);
        let query = row.with(&[("select", "predictionId")]);
        let found = self.database.select("matches", &query).await;
        let id = found.as_ref().ok().and_then(|rows| rows.first()?["predictionId"].as_str());
        let id = id.filter(|id| !id.is_empty()).map(str::to_owned);
        if id.is_none() {
            let error = found.err().map(|error| error.to_string());
            let fields = json!({ "error": error, "matchId": match_id });
            let message = "[BETS] Skipping Twitch closure because predictionId is unavailable";
            log::info(message, fields);
        }
        id
    }

    /// Ends a match that Valve gives no result for.
    async fn not_scored(self: &Arc<Self>, channel: &Arc<Channel>, match_id: &str) {
        let view = channel.view();
        let streamer = &view.streamer;
        let fields = json!({ "matchId": match_id, "name": streamer.name });
        log::info("This is likely a no stats recorded match", fields);
        if view.online {
            let options = json!({ "emote": "D:", "matchId": match_id });
            self.say(streamer, Gate::None, self.t(streamer, "bets.notScored", options));
            let prediction = self.open_prediction_of(&channel.token, match_id).await;
            if let Ok(Some(prediction)) = prediction {
                if self.refund(&streamer.twitch_id, &prediction).await {
                    self.replace_prediction(&prediction, None, None).await;
                }
            }
        }
        // Nobody can give it a result either.
        if let Err(error) = mark_reminded(&self.store, &channel.token, match_id).await {
            let fields = json!({ "error": error.to_string(), "matchId": match_id });
            log::error("[BETS] Error suppressing unresolved reminder", fields);
        }
        self.reset_match(channel).await;
    }

    /// Changes the match with the prediction `old`, for example after a refund.
    pub(crate) async fn replace_prediction(
        &self,
        old: &str,
        new: Option<&str>,
        hero: Option<&str>,
    ) {
        let mut changes = json!({ "predictionId": new, "updated_at": time::iso(Timestamp::now()) });
        if let Some(hero) = hero {
            changes["hero_name"] = hero.into();
        }
        let old = format!("eq.{old}");
        let query = [("predictionId", old.as_str()), ("select", "id")];
        if let Err(error) = self.database.update("matches", &query, &changes).await {
            let fields = json!({ "error": error.to_string() });
            log::error("[BETS] Could not store the new prediction", fields);
        }
    }

    /// The check can close the match, which can start a check, so its type has to be hidden.
    fn start_exit_check(self: &Arc<Self>, channel: &Arc<Channel>, match_id: String) {
        let (app, channel) = (Arc::clone(self), Arc::clone(channel));
        let check: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
            let is_running = |channel: &Channel| {
                channel.update(|state| std::mem::replace(&mut state.game.checking_exit, true))
            };
            if is_running(&channel) {
                let fields = json!({ "matchId": match_id, "name": channel.view().streamer.name });
                let message = "[BETS] Already checking early DC winner, skipping duplicate call";
                log::info(message, fields);
                return;
            }
            app.check_exit(&channel, &match_id).await;
            channel.update(|state| state.game.checking_exit = false);
        });
        tokio::spawn(check);
    }

    async fn has_no_result(&self, channel: &Channel, match_id: &str) -> bool {
        let row = Row::new(channel, match_id);
        let query = row.with(&[("won", "is.null"), ("select", "id")]);
        self.database.select("matches", &query).await.is_ok_and(|rows| !rows.is_empty())
    }

    /// The streamer left before the end. Asks Steam for the result until it is known.
    async fn check_exit(self: &Arc<Self>, channel: &Arc<Channel>, match_id: &str) {
        let view = channel.view();
        let fields = json!({ "matchId": match_id, "name": view.streamer.name });
        if !self.has_no_result(channel, match_id).await {
            let message =
                "[BETS] Match already closed or not found, skipping early DC winner check";
            log::info(message, fields);
            return;
        }
        let message = "[BETS] Streamer exited the match before it ended with a winner";
        log::info(message, fields.clone());
        let unresolved = self.store_snapshot(channel, &view, match_id).await;
        if view.streamer.is_high_mmr() {
            // Valve does not publish these matches.
            let message = "[BETS] High MMR player detected, prompting for manual resolution";
            log::info(message, fields);
            self.ask_moderators(channel, &unresolved).await;
            return;
        }

        let mut checks = 0;
        loop {
            if is_back(&channel.view(), match_id) {
                let message = "[BETS] Streamer rejoined the match, skipping early DC winner check";
                log::info(message, fields);
                return;
            }
            if !self.has_no_result(channel, match_id).await {
                let message = "[BETS] Match already ended, skipping early DC winner check";
                log::info(message, fields);
                return;
            }
            if checks == EXIT_CHECKS {
                if channel.view().online {
                    let message = "Exceeded maximum retries for early DC match check, \
                        prompting for manual resolution";
                    log::info(message, fields);
                    self.ask_moderators(channel, &unresolved).await;
                }
                return;
            }
            let request = json!({ "match_id": match_id.parse::<u64>().unwrap_or_default() });
            let answer = self.steam.request("getMatchMinimalDetails", [request], VALVE_TIMEOUT);
            let answer = answer.await;
            let outcome =
                answer.as_ref().ok().and_then(|a| a["matches"][0]["match_outcome"].as_u64());
            let winner = match outcome {
                Some(2) => Team::Radiant,
                Some(3) => Team::Dire,
                Some(4..) => {
                    self.not_scored(channel, match_id).await;
                    return;
                }
                _ => {
                    checks += 1;
                    let mut fields = fields.clone();
                    fields["error"] = json!(answer.err().map(|error| error.to_string()));
                    fields["retryCount"] = checks.into();
                    log::info("Invalid match data response, scheduling retry", fields);
                    sleep(EXIT_CHECK_EVERY).await;
                    continue;
                }
            };
            log::info("Successfully retrieved match result for early DC", fields);
            self.close_bets(channel, Some(winner), answer.as_ref().ok()).await;
            return;
        }
    }

    /// Stores what is known about a match that the streamer left, for the messages about it.
    async fn store_snapshot(&self, channel: &Channel, view: &View, match_id: &str) -> Unresolved {
        let known = channel.update(|state| state.game.snapshot.clone());
        let known = if known.match_id == match_id { known } else { Snapshot::default() };
        let known = match &view.packet {
            Some(packet) => known.finish(packet),
            None => known,
        };
        let now = time::iso(Timestamp::now());
        let mut changes = json!({
            "dire_score": number(known.dire_score),
            "kda": {
                "assists": number(known.assists), "deaths": number(known.deaths),
                "duration": number(known.duration), "kills": number(known.kills)
            },
            "radiant_score": number(known.radiant_score),
            "updated_at": now
        });
        if let Some(hero) = known.hero_name {
            changes["hero_name"] = hero.into();
        }
        // Not if there already is a result or a snapshot. The reminder counts from `updated_at`.
        let row = Row::new(channel, match_id);
        let query = row.with(&[("won", "is.null"), ("kda", "is.null"), ("select", "id")]);
        if let Err(error) = self.database.update("matches", &query, &changes).await {
            let fields = json!({ "error": error.to_string(), "matchId": match_id });
            log::error("[BETS] Could not store the unfinished match", fields);
        }
        Unresolved::new(match_id, changes)
    }

    /// Has `!won` and `!lost` apply to this match, and says so in chat.
    async fn ask_moderators(self: &Arc<Self>, channel: &Channel, unresolved: &Unresolved) {
        let match_id = &unresolved.match_id;
        let now = Timestamp::now();
        let pending = json!({ "matchId": match_id, "timestamp": now.as_millisecond() });
        let key = channel.key("pendingManualResolution");
        // Without it the two commands still find the match that ended last.
        if let Err(error) = self.store.set(&key, &pending.to_string()).await {
            let fields = json!({ "error": error.to_string(), "matchId": match_id });
            log::error("[BETS] Error flagging manual resolution", fields);
        }
        let View { streamer, online, .. } = channel.view();
        if online && streamer.is_on("tellChatBets") {
            let options = json!({
                "details": unresolved.describe(now), "emote": "PauseChamp", "matchId": match_id
            });
            self.say(&streamer, Gate::None, self.t(&streamer, "bets.manualResolution", options));
        }
    }

    /// Forgets the current match, in memory and in Redis. Does nothing while Redis is away, so
    /// that a match it still tracks is not closed twice.
    pub async fn reset_match(&self, channel: &Channel) {
        if !self.delete_match_data(channel).await {
            return;
        }
        channel.update(|state| state.game.reset(&self.queue));
        self.overlays.send(&channel.token, "aegis-picked-up", &json!({}));
        self.overlays.send(&channel.token, "roshan-killed", &json!({}));
    }

    /// Deletes what Redis holds about the current match. Returns whether that worked.
    pub(crate) async fn delete_match_data(&self, channel: &Channel) -> bool {
        let deleted = async {
            let stored = self.store.get(&channel.key("matchId")).await?;
            channel.update(|state| state.game.forget_stored());
            let view = channel.view();
            let match_id = stored.as_deref().or(view.match_id()).unwrap_or("undefined");
            let mut keys: Vec<_> = ["lobbyType", "gameMode", "steamServerId"]
                .iter()
                .map(|name| format!("{match_id}:{}:{name}", channel.token))
                .collect();
            keys.extend(view.streamer.steam_id.map(|id| format!("{id}:medal")));
            let own = [
                "aegis",
                "matchId",
                "heroRecords",
                "passiveMidas",
                "passiveTp",
                "playingHero",
                "playingHeroSlot",
                "playingTeam",
                "roshan",
                "treadtoggle",
                "pendingManualResolution",
            ];
            keys.extend(own.map(|name| channel.key(name)));
            self.store.delete(&keys).await
        };
        deleted
            .await
            .inspect_err(|error| {
                log::error("err deleteRedisData", json!({ "error": error.to_string() }));
            })
            .is_ok()
    }

    /// Tells chat how many other streamers are in the match, once per match.
    async fn announce_streamers(self: &Arc<Self>, channel: &Channel, match_id: &str) {
        let view = channel.view();
        let streamer = &view.streamer;
        if !view.online || !streamer.is_on("streamersAnnounce") {
            return;
        }
        let key = channel.key("streamersAnnounced");
        let announced = async {
            if self.store.get(&key).await?.as_deref() == Some(match_id) {
                return Ok(());
            }
            let players = self.roster(&view).await?.players;
            let count = self.other_streamers(Some(match_id), &players, &channel.token).await;
            if count > 0 {
                self.store.set(&key, match_id).await?;
                let text = self.t(streamer, "streamersInMatchAnnounce", json!({ "count": count }));
                self.say(streamer, Gate::Setting("streamersAnnounce"), text);
            }
            Ok::<_, Error>(())
        };
        if let Err(error) = announced.await {
            let fields = json!({ "error": error.to_string() });
            log::error("[BETS] Could not announce the other streamers", fields);
        }
    }
}

/// Whether the streamer plays the match again. After its end the packets still name it.
fn is_back(view: &View, match_id: &str) -> bool {
    view.packet.as_ref().is_some_and(|packet| {
        let state = get(packet, &["map", "game_state"]);
        view.match_id() == Some(match_id)
            && state.is_none_or(|state| state != "DOTA_GAMERULES_STATE_POST_GAME")
    })
}

#[cfg(test)]
mod tests {
    use super::highest;

    #[test]
    fn a_cleared_number_never_replaces_a_real_one() {
        assert_eq!(highest(Some(0.0), Some(12.0)), Some(12.0));
        assert_eq!(highest(Some(13.0), Some(12.0)), Some(13.0));
        assert_eq!(highest(None, Some(0.0)), Some(0.0));
        assert_eq!(highest(None, None), None);
    }
}
