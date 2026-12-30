//! Known players in a match. Port of `notableplayers.ts`.

use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use serde_json::{json, Value};

use crate::app::App;
use crate::channel::{Channel, View};
use crate::commands::lobby::flag;
use crate::heroes::name_or_color;
use crate::roster::{HeroesStatus, Player, Roster, Source};

const SHOWN_FOR: Duration = Duration::from_secs(2 * 60);

#[derive(Clone, Debug)]
pub struct Notable {
    /// The answer to `!np`.
    pub description: String,
    /// The list the overlay expects.
    pub players: Vec<Value>,
}

/// The first text that says something.
fn first_text<'a>(texts: impl IntoIterator<Item = Option<&'a str>>) -> Option<&'a str> {
    texts.into_iter().flatten().find(|text| !text.is_empty())
}

impl App {
    /// `use_own_hero` names the streamer's hero from their packet, which is newer than the
    /// roster. `Err` holds the answer for the viewer.
    pub async fn notable_players(
        &self,
        view: &View,
        roster: &Roster,
        use_own_hero: bool,
    ) -> Result<Notable, String> {
        let streamer = &view.streamer;
        let failed = |_| self.t(streamer, "gameNotFound", Value::Null);
        // Names from the draft come without ranks, so there is nothing to ask Steam.
        let (players, intro): (Vec<Player>, _) = match roster.heroes_status {
            Some(status) => {
                let key = match status {
                    HeroesStatus::Failed => "notablePlayersNoHeroes",
                    HeroesStatus::Waiting => "notablePlayersWaitingHeroes",
                };
                let note = self.t(streamer, key, Value::Null);
                (roster.players.clone(), format!("[{note}]: "))
            }
            None => {
                let found = self
                    .match_players(&streamer.locale, view.match_id(), &roster.players)
                    .await?;
                let mode = match found.game_mode.filter(|mode| *mode != 0) {
                    Some(mode) => {
                        let mode = self.mongo.find_one("gameModes", json!({ "id": mode })).await;
                        mode.map_err(failed)?
                    }
                    None => None,
                };
                let mode = mode.as_ref().and_then(|mode| mode["name"].as_str());
                let mode = mode.map(|mode| format!("{mode} ")).unwrap_or_default();
                let intro = format!("{mode}[{} avg]: ", found.average());
                (found.players, intro)
            }
        };
        let accounts: Vec<u32> = players.iter().filter_map(|player| player.account_id).collect();
        let known = if accounts.is_empty() {
            Vec::new()
        } else {
            let filter = json!({
                "account_id": { "$in": accounts },
                "channel": { "$in": [null, streamer.twitch_id] }
            });
            self.mongo.find("notablePlayers", filter).await.map_err(failed)?
        };
        // These accounts are certain, but come without names. A name read from a clip could
        // belong to someone else.
        let is_certain = roster.source == Source::SourceTv;
        let summaries =
            if is_certain { self.summaries(&accounts).await } else { Default::default() };
        let own_hero = view.get(&["hero", "id"]).and_then(Value::as_i64).filter(|_| use_own_hero);
        let own_hero = own_hero.and_then(|id| u32::try_from(id).ok());

        let with_flags = streamer.is_on("notablePlayersOverlayFlagsCmd");
        let (mut list, mut shown) = (Vec::new(), Vec::new());
        for (index, player) in players.iter().enumerate() {
            let entry = known.iter().find(|entry| {
                player.account_id.is_some_and(|id| entry["account_id"].as_u64() == Some(id.into()))
            });
            let is_visible = entry.is_some()
                || (is_certain && player.account_id.is_some())
                || player.name.as_deref().is_some_and(|name| !name.is_empty())
                || (player.account_id.is_none() && player.hero_id.is_some());
            if !is_visible {
                continue;
            }
            let summary = player.account_id.and_then(|account| summaries.get(&account));
            let name = first_text([
                entry.and_then(|entry| entry["name"].as_str()),
                summary.and_then(|summary| summary.name.as_deref()),
                player.name.as_deref().filter(|_| !is_certain),
            ]);
            let unnamed = format!("Player {}", index + 1);
            let name = self.moderator.moderate(name.unwrap_or(&unnamed)).await;
            let country = first_text([
                entry.and_then(|entry| entry["country_code"].as_str()),
                summary.and_then(|summary| summary.country.as_deref()),
            ]);
            let is_me = player.account_id.is_some() && player.account_id == streamer.steam_id;
            let hero_name = match own_hero.filter(|_| is_me) {
                Some(hero) => name_or_color(hero, Some(index)),
                None if player.slot.is_some() || player.hero_id.is_some() => {
                    name_or_color(player.hero_id.unwrap_or_default(), Some(index))
                }
                None => None,
            }
            .unwrap_or("?");
            let country_flag = country.filter(|_| with_flags).map(flag);
            let country_flag = country_flag.map(|flag| format!("{flag} ")).unwrap_or_default();
            shown.push(match roster.heroes_status {
                Some(_) => format!("{country_flag}{name}"),
                None => format!("{country_flag}{name} ({hero_name})"),
            });
            list.push(json!({
                "account_id": player.account_id.unwrap_or_default(),
                "country_code": country.unwrap_or_default(),
                "heroId": player.hero_id.unwrap_or_default(),
                "heroName": hero_name,
                "isMe": is_me,
                "name": name,
                "position": index
            }));
        }
        let names = if shown.is_empty() {
            self.t(streamer, "noNotable", Value::Null)
        } else {
            shown.join(" · ")
        };
        Ok(Notable { description: format!("{intro}{names}"), players: list })
    }

    /// Shows the known players on the overlay for two minutes.
    pub async fn send_notable_players(self: &Arc<Self>, channel: &Arc<Channel>) {
        let view = channel.view();
        if !view.online || !view.streamer.is_on("notablePlayersOverlay") {
            return;
        }
        let roster = match self.roster(&view).await {
            Ok(roster) => roster,
            Err(error) => {
                let fields = json!({ "error": error.to_string() });
                log::error("[GSI] Could not look up the players", fields);
                return;
            }
        };
        let Ok(Notable { players, .. }) = self.notable_players(&view, &roster, false).await else {
            return;
        };
        if players.is_empty() {
            return;
        }
        self.overlays.send(&channel.token, "notable-players", &json!(players));
        let (app, token) = (Arc::clone(self), Arc::clone(&channel.token));
        self.queue.add(SHOWN_FOR, async move {
            app.overlays.send(&token, "notable-players", &Value::Null);
        });
    }
}
