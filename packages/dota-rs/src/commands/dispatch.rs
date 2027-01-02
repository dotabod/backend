//! Gathers what each command needs and carries out what it decides.

use std::env;
use std::sync::Arc;

use dotabod_common::disable::{self, Reason};
use dotabod_common::{log, time};
use jiff::Timestamp;
use serde_json::{json, Value};

use super::answers::{self, Ask};
use super::control::{self, State, Step};
use super::current::{is_public, Current};
use super::gate::Run;
use super::history::{self, Past};
use super::run::{Answers, Commands, Sender};
use super::song::{self, Moderator};
use super::table::Action;
use super::{debug, live, lobby, manual, medals, notables, rank, rating, services};
use crate::channel::{Channel, View};
use crate::error::Error;
use crate::heroes::name_or_color;
use crate::mmr::MmrChange;
use crate::packet::{get, is_arcade, is_playing_match, is_spectator};
use crate::record::{Options, RANKED, RESET_KEY};
use crate::roster::Roster;

impl<M: Moderator + Send + 'static> Commands<M> {
    /// Returns the lines to answer with, of which the first replies to the viewer. An error means
    /// that Node gives no answer either.
    pub(super) async fn run(
        &self,
        channel: &Arc<Channel>,
        view: &View,
        sender: Sender<'_>,
        run: &Run,
        answers: &Answers<'_>,
    ) -> Result<Vec<String>, Error> {
        let (app, streamer) = (&self.app, &*view.streamer);
        let (action, i18n, now) = (run.command.action, app.translations(), Timestamp::now());
        let nobody = Roster::default();
        let ask = Ask {
            i18n: &i18n,
            streamer,
            current: Current {
                packet: view.packet.as_deref(),
                fresh: app.is_fresh(view),
                is_dev: app.config.is_dev,
            },
            roster: &nobody,
            used: &run.used,
            args: &run.args,
            multi_account: view.multi_account,
        };
        if action == Action::Np {
            if let Some(text) = self.before_np(&ask, view, sender).await {
                return Ok(text.into_iter().collect());
            }
        }
        let roster = if needs_roster(action, &ask) {
            match app.roster(view).await {
                Ok(roster) => roster,
                // Node repeats the error in chat, which can hold the addresses of servers.
                Err(_) if answers_failed_lookup(action) => {
                    return Ok(vec![ask.t("gameNotFound", json!({}))]);
                }
                Err(error) => return Err(error.into()),
            }
        } else {
            Roster::default()
        };
        let ask = Ask { roster: &roster, ..ask };

        if let Some(text) = answers::answer(action, &ask) {
            return Ok(vec![text]);
        }
        let database = &*app.database;
        let past = Past { database, stream_start: streamer.stream_started, now };
        if let Some(lines) = history::answer(action, &ask, past).await {
            return Ok(lines);
        }
        if let Some(text) = live::answer(action, &ask, &**app, &app.steam).await? {
            return Ok(vec![text]);
        }
        if let Some(text) = lobby::answer(action, &ask, &**app, &app.steam, database).await {
            return Ok(vec![text]);
        }
        let state = State {
            user: sender.name,
            channel: sender.channel,
            live: view.online,
            beta_tester: streamer.beta_tester,
            now,
        };
        let steps = match control::steps(action, &ask, state) {
            Some(steps) => Some(steps),
            None => rating::steps(action, &ask, state, database).await,
        };
        if let Some(steps) = steps {
            self.carry_out(channel, steps, answers).await?;
            return Ok(Vec::new());
        }
        let text = match action {
            Action::Avg | Action::Gm | Action::Np => {
                Some(self.about_players(action, &ask, view, answers).await)
            }
            Action::Count => {
                Some(services::connections(&ask, app.channels.len(), app.overlays.count()))
            }
            Action::Lost | Action::Won => {
                let won = action == Action::Won;
                Some(manual::resolve(app, channel, &ask, sender.name, won).await?)
            }
            Action::Mmr => {
                let answer = rank::answer(app, &ask, sender.channel, &self.moderator).await;
                answer.and_then(|(text, reply)| say_or_return(answers, text, reply))
            }
            Action::Modsonly | Action::Pleb => {
                let (twitch, id) = (&app.twitch, streamer.twitch_id.as_str());
                let say = |text, reply| answers.say(text, reply);
                if action == Action::Pleb {
                    self.rooms.let_pleb_in(&ask, twitch, id, say).await?;
                } else {
                    self.rooms.toggle_mods_only(&ask, twitch, id, say).await?;
                }
                None
            }
            Action::Roshan => {
                let (roshan, aegis) =
                    (format!("{}:roshan", streamer.token), format!("{}:aegis", streamer.token));
                let (roshan, aegis) =
                    tokio::join!(app.store.get_json(&roshan), app.store.get_json(&aegis));
                let (roshan, aegis) = (roshan?, aegis?);
                let now = now.as_millisecond();
                Some(lobby::objectives(&ask, roshan.as_ref(), aegis.as_ref(), now))
            }
            Action::Set => Some(self.cosmetics(&ask, view).await?),
            Action::Song => Some(song::answer(&ask, &self.last_fm, &self.moderator).await),
            Action::Streamers if !view.online => Some(not_live(&ask)),
            Action::Streamers if !is_playing(&ask) => Some(ask.not_playing()),
            Action::Streamers => {
                let (players, token) = (&roster.players, &streamer.token);
                let count = app.other_streamers(view.match_id(), players, token).await;
                Some(ask.t("streamersInMatch", json!({ "count": count, "emote": "Okayge" })))
            }
            Action::Test => {
                let said = debug::run(app, channel, view, &ask, sender.channel, sender.id).await;
                said.and_then(|text| say_or_return(answers, text, false))
            }
            Action::Version => {
                let (steam, chat, events) = tokio::join!(
                    services::version_of(&app.steam),
                    services::version_of(&app.chat),
                    services::version_of(&app.events),
                );
                let own = env::var("COMMIT_HASH").ok();
                Some(services::versions(&ask, [own, steam, chat, events]))
            }
            Action::Wl => self.record(&ask, view).await?,
            // Answered above.
            _ => None,
        };
        Ok(text.into_iter().collect())
    }

    /// What comes before the list of players. The outer `None` means to go on, the inner one that
    /// there is nothing to say.
    async fn before_np(
        &self,
        ask: &Ask<'_>,
        view: &View,
        sender: Sender<'_>,
    ) -> Option<Option<String>> {
        if ask.streamer.steam_id.is_none() {
            return Some(Some(ask.no_steam_account()));
        }
        if self.is_moderator(sender) {
            let (mongo, id) = (&self.app.mongo, &ask.streamer.twitch_id);
            match notables::edit(ask, id, sender.name, mongo, &self.moderator).await {
                Ok(None) => {}
                Ok(Some(text)) => return Some(Some(text)),
                Err(error) => {
                    let fields = json!({ "error": error.to_string() });
                    log::error("Error in addremovehandler command", fields);
                    return Some(None);
                }
            }
        }
        (!view.online).then(|| Some(not_live(ask)))
    }

    async fn about_players(
        &self,
        action: Action,
        ask: &Ask<'_>,
        view: &View,
        answers: &Answers<'_>,
    ) -> String {
        if let Err(text) = medals::check_match(ask) {
            return text;
        }
        if let Some(note) = medals::clipping_note(ask) {
            answers.take_suggestion();
            return note;
        }
        let answer = match action {
            Action::Avg => self.average(ask, view).await,
            Action::Gm => self.medals(ask, view).await,
            _ => self.notable(ask, view).await,
        };
        answer.unwrap_or_else(|answer| answer)
    }

    /// `Err` holds the answer for the viewer.
    async fn average(&self, ask: &Ask<'_>, view: &View) -> Result<String, String> {
        let (locale, players) = (&ask.streamer.locale, &ask.roster.players);
        let average = self.app.average_rank(locale, view.match_id(), players).await?;
        Ok(format!("{average} - {}", ask.t("averageRank", json!({}))))
    }

    /// `Err` holds the answer for the viewer.
    async fn medals(&self, ask: &Ask<'_>, view: &View) -> Result<String, String> {
        let (locale, players) = (&ask.streamer.locale, &ask.roster.players);
        let found = self.app.match_players(locale, view.match_id(), players).await?;
        let names = self.app.mongo.find("medals", json!({})).await;
        let names = names.map_err(|_| ask.t("gameNotFound", json!({})))?;
        let average = self.app.average_rank(locale, view.match_id(), players).await?;
        let roster = Roster { players: found.players, ..Roster::default() };
        Ok(medals::list(&Ask { roster: &roster, ..*ask }, &found.cards, &names, &average))
    }

    /// `Err` holds the answer for the viewer.
    async fn notable(&self, ask: &Ask<'_>, view: &View) -> Result<String, String> {
        let text = self.app.notable_players(view, ask.roster, true).await?.description;
        if !ask.streamer.is_on("streamersNpSuffix") {
            return Ok(text);
        }
        let (players, token) = (&ask.roster.players, &ask.streamer.token);
        let others = self.app.other_streamers(view.match_id(), players, token).await;
        if others == 0 {
            return Ok(text);
        }
        Ok(format!("{text} · {}", ask.t("streamersSuffix", json!({ "count": others }))))
    }

    async fn cosmetics(&self, ask: &Ask<'_>, view: &View) -> Result<String, Error> {
        let hero = ask.current.packet.and_then(|packet| get(packet, &["hero", "id"])?.as_u64());
        let hero = hero.filter(|id| *id > 0 && view.match_id().is_some());
        let Some(hero) = hero.and_then(|id| u32::try_from(id).ok()) else {
            return Ok(ask.not_playing());
        };
        let hero = name_or_color(hero, None).unwrap_or_default();
        let count = self.app.capture_cosmetics(view).await?;
        if count == 0 {
            return Ok(ask.t("cosmetics.empty", json!({ "heroName": hero })));
        }
        let url = format!("dotabod.com/{}/set", ask.streamer.name);
        Ok(ask.t("cosmetics.list", json!({ "count": count, "heroName": hero, "url": url })))
    }

    async fn record(&self, ask: &Ask<'_>, view: &View) -> Result<Option<String>, Error> {
        let streamer = ask.streamer;
        if streamer.steam_id.is_none() {
            return Ok(Some(ask.no_steam_account()));
        }
        let packet = ask.current.packet;
        let playing = !packet.is_some_and(|packet| is_arcade(packet) || is_spectator(packet));
        let mut options = Options { with_mmr: streamer.is_on("mmr-tracker"), ..Options::default() };
        if let Some(match_id) = view.match_id().filter(|id| playing && is_public(id)) {
            let key = format!("{match_id}:{}:lobbyType", streamer.token);
            let lobby = self.app.store.get_number(&key).await?;
            options.ranked_first = lobby.map(|lobby| lobby == RANKED as f64);
        }
        let record = self.app.record(streamer, &options).await;
        Ok(record.message.filter(|text| !text.is_empty()))
    }

    async fn carry_out(
        &self,
        channel: &Arc<Channel>,
        steps: Vec<Step>,
        answers: &Answers<'_>,
    ) -> Result<(), Error> {
        let (app, token) = (&self.app, &*channel.token);
        for step in steps {
            match step {
                Step::Say { text, reply } => answers.say(text, reply),
                Step::Save { key, value } => self.save(token, key, value).await,
                Step::ResetRecord { at } => {
                    self.save(token, RESET_KEY, json!(at)).await;
                    channel.update(|state| {
                        state.streamer_mut().update_setting(RESET_KEY, json!(at));
                    });
                    app.send_record(channel, false);
                }
                Step::UpdateUser(columns) => self.update("users", token, columns).await,
                Step::UpdateMatch { id, columns } => self.update("matches", &id, columns).await,
                Step::Rate(rating) => {
                    let change = MmrChange {
                        token,
                        steam_id: rating.steam_id,
                        current: rating.current,
                        new: rating.new,
                        force: rating.force,
                        tell_chat: rating.tell_chat.then(|| answers.unthreaded()),
                    };
                    // The match is still corrected, like in Node.
                    if let Err(error) = app.update_mmr(change).await {
                        let fields = json!({ "error": error.to_string() });
                        log::error("[COMMAND] Failed to update MMR", fields);
                    }
                }
                Step::Overlay { event, argument: Some(argument) } => {
                    app.overlays.send(token, event, argument);
                }
                // An empty list of arguments. `()` would arrive as one that is null.
                Step::Overlay { event, argument: None } => {
                    app.overlays.send(token, event, &[(); 0]);
                }
                Step::Enable => disable::enable(&app.database, token, None, false).await,
                Step::Disable { details } => {
                    let reason = Reason::ManualDisable;
                    // The error is already logged.
                    let _ = disable::disable(&app.database, token, reason, details).await;
                }
            }
        }
        Ok(())
    }

    /// Goes on after an error, like Node, which does not look at the result.
    async fn save(&self, token: &str, key: &str, value: Value) {
        let now = time::iso(Timestamp::now());
        let row = json!({ "key": key, "updated_at": now, "userId": token, "value": value });
        let _ = self.app.database.upsert("settings", "userId,key", &row).await;
    }

    /// As `save`, for some columns of a row.
    async fn update(&self, table: &str, id: &str, mut columns: Value) {
        columns["updated_at"] = time::iso(Timestamp::now()).into();
        let query = [("id", &*format!("eq.{id}"))];
        let _ = self.app.database.update(table, &query, &columns).await;
    }
}

/// Says what is not a reply right away, and returns what is.
fn say_or_return(answers: &Answers<'_>, text: String, reply: bool) -> Option<String> {
    if reply {
        return Some(text);
    }
    answers.say(text, false);
    None
}

fn not_live(ask: &Ask<'_>) -> String {
    ask.t("notLive", json!({ "emote": "PauseChamp" }))
}

fn is_playing(ask: &Ask<'_>) -> bool {
    let is_dev = ask.current.is_dev;
    ask.current.packet.is_some_and(|packet| is_playing_match(packet, true, is_dev))
}

/// Whether the viewer hears that the players could not be looked up. The other commands say
/// nothing then.
fn answers_failed_lookup(action: Action) -> bool {
    !matches!(
        action,
        Action::Avg | Action::Gm | Action::Lg | Action::Np | Action::Smurfs | Action::Streamers
    )
}

/// Looking players up asks MongoDB and Vision, so it is only done if the answer needs it.
fn needs_roster(action: Action, ask: &Ask<'_>) -> bool {
    let for_player = !ask.args.is_empty();
    let in_match = ask.current.match_id().is_some_and(is_public);
    match action {
        Action::Aghs | Action::Innate | Action::Shard => for_player && ask.current.has_hero(),
        Action::Hero => history::is_slot(ask.args) && ask.current.has_hero(),
        Action::D2pt | Action::Gpm | Action::Xpm => for_player,
        Action::Apm | Action::Dotabuff | Action::Opendota | Action::Profile => {
            for_player && in_match
        }
        Action::Geo => ask.current.match_id().is_some(),
        Action::Items | Action::Stats => in_match,
        Action::Lg | Action::Smurfs => in_match && ask.streamer.steam_id.is_some(),
        Action::Avg | Action::Gm | Action::Np => medals::check_match(ask).is_ok(),
        Action::Streamers => is_playing(ask),
        _ => false,
    }
}
