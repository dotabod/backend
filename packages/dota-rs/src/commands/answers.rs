//! Answers that need nothing but the live packet, the roster and the settings.

use dotabod_common::i18n::I18n;
use serde_json::{json, Value};

use super::current::Current;
use super::player::{find, Found, Request};
use super::table::Action;
use crate::game_data::{skill, SkillKind};
use crate::heroes::{by_id, name_or_color, with_link};
use crate::packet::{get, get_str, is_playing_match};
use crate::roster::Roster;
use crate::streamer::Streamer;

const TRANSLATIONS_URL: &str = "crowdin.com/project/dotabod";
pub const FEATURES_URL: &str = "dotabod.com/dashboard/features";

#[derive(Clone, Copy)]
pub struct Ask<'a> {
    pub i18n: &'a I18n,
    pub streamer: &'a Streamer,
    pub current: Current<'a>,
    /// Empty for commands that do not look at other players.
    pub roster: &'a Roster,
    pub used: &'a str,
    pub args: &'a [String],
    /// Whether the streamer's Steam account is linked to several Dotabod accounts.
    pub multi_account: bool,
}

/// `None` for commands that need more than this.
pub fn answer(action: Action, ask: &Ask<'_>) -> Option<String> {
    Some(match action {
        Action::Aghs => ask.skill(SkillKind::Scepter),
        Action::Apm => ask.actions_per_minute(),
        Action::Commands => ask.commands_page(),
        Action::D2pt => ask.build(),
        Action::Delay => ask.delay(),
        Action::Dotabod => {
            ask.t("dotabod", json!({ "author": "@techleed ", "url": "dotabod.com" }))
        }
        Action::Friends => ask.friends(),
        Action::Gpm => ask.gold_per_minute(),
        Action::Innate => ask.skill(SkillKind::Innate),
        Action::Locale => ask.translators(),
        Action::Match => ask.match_id(),
        Action::Ping => ask.t("ping", json!({ "emote": "EZ Clap" })),
        Action::Shard => ask.skill(SkillKind::Shard),
        Action::Steam => match ask.streamer.steam_id {
            Some(id) => format!("steamid.xyz/{id}"),
            None => ask.no_steam_account(),
        },
        Action::Winprobability => match ask.current.match_id() {
            Some(_) => ask.t("matchDataValveDisabled", json!({ "emote": "PoroSad" })),
            None => ask.t("gameNotFound", json!({})),
        },
        Action::Xpm => ask.experience_per_minute(),
        _ => return None,
    })
}

impl<'a> Ask<'a> {
    pub fn t(&self, key: &str, options: Value) -> String {
        self.i18n.t(&self.streamer.locale, key, &options)
    }

    pub fn not_playing(&self) -> String {
        self.t("notPlaying", json!({ "emote": "PauseChamp" }))
    }

    pub fn missing_match_data(&self) -> String {
        self.t("missingMatchData", json!({ "emote": "PauseChamp" }))
    }

    pub fn no_steam_account(&self) -> String {
        if self.multi_account {
            self.t("multiAccount", json!({ "url": FEATURES_URL }))
        } else {
            self.t("unknownSteam", json!({}))
        }
    }

    pub fn find_player(&self) -> Result<Found<'a>, String> {
        let locale = &self.streamer.locale;
        let request = Request { i18n: self.i18n, locale, used: self.used, args: self.args };
        find(self.current.packet, self.roster, request)
    }

    /// Like `find_player`, for commands that need a match with an ID.
    pub fn find_in_match(&self) -> Result<Found<'a>, String> {
        let Some(match_id) = self.current.match_id() else {
            return Err(self.not_playing());
        };
        if !super::current::is_public(match_id) {
            return Err(self.t("gameNotFound", json!({})));
        }
        let found = self.find_player()?;
        if found.has_hero {
            Ok(found)
        } else {
            Err(self.missing_match_data())
        }
    }

    fn skill(&self, kind: SkillKind) -> String {
        if !self.current.has_hero() {
            return self.not_playing();
        }
        let found = match self.find_player() {
            Ok(found) => found,
            Err(answer) => return answer,
        };
        let hero = found.hero_id.and_then(by_id);
        let Some(hero) = hero else {
            return self.t("gameNotFound", json!({}));
        };
        let (key, missing) = match kind {
            SkillKind::Innate => ("innate", None),
            SkillKind::Scepter => ("aghs", Some("noAghs")),
            SkillKind::Shard => ("shard", Some("noShard")),
        };
        let name = found.hero_name();
        let text = match (skill(&hero.key, kind), missing) {
            (Some(Some(skill)), _) => self.t(
                key,
                json!({ "description": skill.description, "heroName": name, "title": skill.title }),
            ),
            (Some(None), Some(missing)) => self.t(missing, json!({ "heroName": name })),
            _ => return self.missing_match_data(),
        };
        with_link(&text, hero.id)
    }

    /// The number Dota sent about the player, or else about the streamer, and whose it is.
    fn statistic(&self, found: &Found<'a>, key: &str) -> (Option<&'a Value>, &'static str) {
        if let Some(number) = found.player.and_then(|player| player.get(key)) {
            return (Some(number), found.hero_name());
        }
        let own = |path: &[&str]| self.current.packet.and_then(|packet| get(packet, path));
        let hero = own(&["hero", "id"]).and_then(Value::as_u64).and_then(|id| id.try_into().ok());
        (own(&["player", key]), name_or_color(hero.unwrap_or_default(), None).unwrap_or_default())
    }

    fn experience_per_minute(&self) -> String {
        self.find_player().map_or_else(
            |answer| answer,
            |found| {
                let (number, hero) = self.statistic(&found, "xpm");
                self.t("xpm", json!({ "heroName": hero, "num": number.unwrap_or(&json!(0)) }))
            },
        )
    }

    fn gold_per_minute(&self) -> String {
        let found = match self.find_player() {
            Ok(found) => found,
            Err(answer) => return answer,
        };
        let (number, hero) = self.statistic(&found, "gpm");
        let Some(number) = number.filter(|number| number.as_f64() != Some(0.0)) else {
            return self.t("gpm_zero", json!({ "heroName": hero, "num": 0 }));
        };
        let gold = |key| self.statistic(&found, key).0.cloned().unwrap_or(json!(0));
        let options = json!({
            "creepKills": gold("gold_from_creep_kills"),
            "heroKills": gold("gold_from_hero_kills"),
            "heroName": hero,
            "num": number,
        });
        self.t("gpm_other", options)
    }

    fn actions_per_minute(&self) -> String {
        let found = match self.find_in_match() {
            Ok(found) => found,
            Err(answer) => return answer,
        };
        let (issued, hero) = self.statistic(&found, "commands_issued");
        let issued = issued.and_then(Value::as_f64).unwrap_or_default();
        let time = self.current.packet.and_then(|packet| get(packet, &["map", "game_time"]));
        let minutes = time.and_then(Value::as_f64).unwrap_or(1.0) / 60.0;
        let rate = if issued == 0.0 { 0.0 } else { (issued / minutes + 0.5).floor() };
        self.t("apm", json!({ "count": rate, "emote": "Chatting", "heroName": hero }))
    }

    fn build(&self) -> String {
        self.find_player().map_or_else(
            |answer| answer,
            |found| {
                let hero = found.hero_name();
                let path = hero.replace(' ', "%20").replace('\'', "%27");
                let url = format!("dota2protracker.com/hero/{path}");
                self.t("dota2pt", json!({ "heroName": hero, "url": url }))
            },
        )
    }

    fn delay(&self) -> String {
        let subscription = self.streamer.subscription.as_ref();
        let delay = self.streamer.settings.get("streamDelay", subscription);
        let seconds = delay.as_f64().unwrap_or_default() / 1000.0;
        if seconds <= 0.0 {
            self.t("streamDelayNone", json!({}))
        } else {
            self.t("streamDelay", json!({ "seconds": seconds }))
        }
    }

    fn commands_page(&self) -> String {
        let name = &self.streamer.name;
        self.t("commandsPage", json!({ "channel": name, "url": format!("dotabod.com/{name}") }))
    }

    fn match_id(&self) -> String {
        match self.current.roster_match_id() {
            Some(id) => self.t("matchId", json!({ "matchId": id })),
            None if self.current.is_custom_game() => self.t("customGameNoMatchId", json!({})),
            None => self.t("currentMatchIdNotFound", json!({})),
        }
    }

    fn friends(&self) -> String {
        let packet = self.current.packet;
        let hero = packet.and_then(|packet| get_str(packet, &["hero", "name"]));
        if hero.unwrap_or_default().is_empty() {
            return self.t("noHero", json!({}));
        }
        let playing =
            packet.is_some_and(|packet| is_playing_match(packet, true, self.current.is_dev));
        match self.current.match_id().filter(|_| playing) {
            Some(id) => self.t("matchId", json!({ "matchId": id })),
            None => self.not_playing(),
        }
    }

    fn translators(&self) -> String {
        let names: &[&str] = match self.streamer.locale.as_str() {
            "en" => &["@techleed"],
            "ru-RU" => &["MorTal", "nikkkolai", "azverin7"],
            "it-IT" => &["OmniXen", "@helle_xxx"],
            "pt-PT" => &["BDN", "chefinhu"],
            "pt-BR" => &["KenjiMomose", "! Eldo"],
            "es-ES" => &["@SirShirou"],
            "hu-HU" => &["@slinkyone", "ggeeli"],
            "cs-CZ" => &["matt100893", "Poody"],
            "uk-UA" => &["@dankYbat"],
            "fa-IR" => &["@RSaber"],
            "tr-TR" => &["Bedirhan"],
            "de-DE" => &["Ostfreeze"],
            "sv-SE" | "fi-FI" => &["@poecco"],
            "pl-PL" => &["PoliG^", "@ProximusPL"],
            _ => {
                return self.t("translated.by", json!({ "count": 0, "url": TRANSLATIONS_URL }));
            }
        };
        let options = json!({
            "count": names.len(),
            "translators": names.join(" · "),
            "url": TRANSLATIONS_URL,
        });
        self.t("translated.by", options)
    }
}

#[cfg(test)]
mod tests {
    use super::super::table::find as find_command;
    use super::super::testing::{all_languages, replay, Case};
    use super::*;

    /// A Vitest test checks the same cases against Node.
    #[tokio::test]
    async fn matches_node() {
        let i18n = all_languages();
        let mut checked = 0;
        for case in replay() {
            let Case { streamer, packet, roster, parsed, multi_account, .. } = case.load().await;
            let command = find_command(&parsed.command).expect("a command");
            for (locale, replies) in case.replies() {
                let streamer = Streamer { locale: locale.clone(), ..streamer.clone() };
                let ask = Ask {
                    i18n: &i18n,
                    streamer: &streamer,
                    current: Current { packet: packet.as_ref(), fresh: true, is_dev: false },
                    roster: &roster,
                    used: &parsed.command,
                    args: &parsed.args,
                    multi_account,
                };
                if let Some(text) = answer(command.action, &ask) {
                    assert_eq!(json!([[text, true]]), *replies, "{} {locale}", case.text());
                    checked += 1;
                }
            }
        }
        assert!(checked > 100, "only {checked} answers were checked");
    }
}
