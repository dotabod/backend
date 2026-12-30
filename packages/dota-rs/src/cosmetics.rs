//! The items a hero wears, and announcements of new features. Port of `cosmetics.ts`,
//! `capture-cosmetics.ts`, `announce-cosmetics.ts` and `announce-features.ts`.

use std::sync::Arc;

use dotabod_common::{log, time};
use jiff::Timestamp;
use serde_json::{json, Value};

use crate::app::App;
use crate::channel::{Channel, View};
use crate::error::Error;
use crate::heroes::name_or_color;
use crate::streamer::{Gate, Streamer};

/// One item per line, sorted by `defindex`. A Vitest test keeps it in step with the package that
/// Node uses.
const ITEMS: &str = include_str!("../data/cosmetics.jsonl");
/// From here on every player sees the heroes. Naming one earlier would help stream snipers.
const REVEALED: [&str; 3] = [
    "DOTA_GAMERULES_STATE_STRATEGY_TIME",
    "DOTA_GAMERULES_STATE_PRE_GAME",
    "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS",
];
const SETTING: &str = "cosmeticsAnnounce";

/// Parts of the default model are not in the list.
fn find_item(defindex: u64) -> Option<Value> {
    let bytes = ITEMS.as_bytes();
    let (mut start, mut end) = (0, bytes.len());
    while start < end {
        let middle = start.midpoint(end);
        let before = bytes[start..middle].iter().rposition(|byte| *byte == b'\n');
        let line_start = before.map_or(start, |at| start + at + 1);
        let after = bytes[middle..end].iter().position(|byte| *byte == b'\n');
        let line_end = after.map_or(end, |at| middle + at);
        let item: Value = serde_json::from_slice(&bytes[line_start..line_end]).ok()?;
        match item["defindex"].as_u64()?.cmp(&defindex) {
            std::cmp::Ordering::Equal => return Some(item),
            std::cmp::Ordering::Less => start = line_end + 1,
            std::cmp::Ordering::Greater => end = line_start,
        }
    }
    None
}

/// Reads `{ "wearable0": 5867, "style0": 1 }`.
fn worn_items(wearables: &Value) -> Vec<Value> {
    let is_item = |key: &str| {
        key.strip_prefix("wearable")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|digit| digit.is_ascii_digit()))
    };
    let wearables = wearables.as_object().into_iter().flatten();
    wearables
        .filter(|(key, _)| is_item(key))
        .filter_map(|(_, id)| find_item(id.as_u64()?))
        .collect()
}

/// Whether a new feature is on. Streamers can choose for each one, or for all of them at once.
pub fn is_enabled(streamer: &Streamer, setting: &str) -> bool {
    let own = streamer.settings.get(setting, streamer.subscription.as_ref());
    own.as_bool().unwrap_or_else(|| streamer.is_on("autoOptInNewFeatures"))
}

impl App {
    /// Stores what the hero in the latest packet wears, for the streamer's page. Returns how many
    /// items that are.
    pub async fn capture_cosmetics(&self, view: &View) -> Result<usize, Error> {
        let (Some(hero_id), Some(match_id)) = (view.hero_id(), view.match_id()) else {
            return Ok(0);
        };
        let items = view.get(&["wearables"]).map(worn_items).unwrap_or_default();
        if !items.is_empty() {
            let row = json!({
                "heroId": hero_id, "heroName": name_or_color(hero_id, None), "items": items,
                "matchId": match_id, "updated_at": time::iso(Timestamp::now()),
                "userId": view.streamer.token
            });
            self.database.upsert("cosmetic_loadouts", "userId,heroId", &row).await?;
        }
        Ok(items.len())
    }

    /// Stores the hero's items once everyone can see the hero, and tells chat once per match and
    /// hero. Safe to call at any time.
    pub(crate) async fn announce_cosmetics(self: &Arc<Self>, channel: &Channel) {
        let view = channel.view();
        let is_revealed =
            view.text(&["map", "game_state"]).is_some_and(|state| REVEALED.contains(&state));
        if !view.online || !is_revealed || !view.is_playing(self.config.is_dev) {
            return;
        }
        if let Err(error) = self.announce_items(channel, &view).await {
            let fields = json!({ "error": error.to_string(), "token": &*channel.token });
            log::error("[cosmetics] failed to announce captured set", fields);
        }
    }

    async fn announce_items(self: &Arc<Self>, channel: &Channel, view: &View) -> Result<(), Error> {
        let streamer = &view.streamer;
        let count = self.capture_cosmetics(view).await?;
        let (Some(hero_id), Some(match_id)) = (view.hero_id(), view.match_id()) else {
            return Ok(());
        };
        if count == 0 || !is_enabled(streamer, SETTING) {
            return Ok(());
        }
        let (key, stamp) = (channel.key("cosmeticsAnnounced"), format!("{match_id}:{hero_id}"));
        if self.store.get(&key).await?.as_deref() == Some(&stamp) {
            return Ok(());
        }
        self.store.set(&key, &stamp).await?;
        let options = json!({
            "count": count, "heroName": name_or_color(hero_id, None),
            "url": format!("dotabod.com/{}/set", streamer.name)
        });
        self.say(streamer, Gate::None, self.t(streamer, "cosmetics.captured", options));
        Ok(())
    }

    /// Tells a streamer once that the bot posts cosmetics now. The database remembers it, so that
    /// it survives the loss of Redis.
    pub(crate) async fn announce_feature(self: &Arc<Self>, channel: &Channel) -> Result<(), Error> {
        let view = channel.view();
        let streamer = &view.streamer;
        let Some(match_id) = view.match_id().filter(|_| view.is_playing(self.config.is_dev)) else {
            return Ok(());
        };
        if channel.update(|state| state.game.feature_told) || !is_enabled(streamer, SETTING) {
            return Ok(());
        }
        let row = json!({
            "key": "featureAnnounced:cosmetics", "updated_at": time::iso(Timestamp::now()),
            "userId": streamer.token, "value": true
        });
        let is_first = self.database.insert_once("settings", "userId,key", &row).await?;
        channel.update(|state| state.game.feature_told = true);
        if !is_first {
            return Ok(());
        }
        let bell = json!({ "isRead": false, "type": "NEW_FEATURE", "userId": streamer.token });
        if let Err(error) = self.database.insert("notifications", &bell).await {
            let message = "[feature-announce] failed to create dashboard notification";
            log::error(message, json!({ "error": error.to_string(), "id": "cosmetics" }));
        }
        let options = json!({ "url": "dotabod.com/dashboard/whats-new" });
        let text = self.t(streamer, "newFeatures.announce.cosmetics", options);
        self.say(streamer, Gate::None, text);
        Ok(self.store.set(&channel.key("featureAnnouncedMatch"), match_id).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn keeps_only_items_the_player_chose() {
        let worn = json!({
            "style0": 1, "wearable0": 5867, "wearable1": 23_683, "wearable2": 98, "wearable3": 48,
            "wearable4": 4289, "wearable5": 8626, "wearable6": 6079, "wearable": 675
        });
        let items = worn_items(&worn);
        let ids: Vec<_> = items.iter().map(|item| item["defindex"].clone()).collect();
        assert_eq!(ids, [5867, 23_683, 4289, 6079]);
        assert_eq!(
            (&items[0]["name"], &items[0]["slot"]),
            (&json!("Iceforged Hair"), &json!("head"))
        );
        assert!(worn_items(&Value::Null).is_empty());
    }

    #[test]
    fn finds_every_item() {
        for line in ITEMS.lines().step_by(97).chain(ITEMS.lines().last()) {
            let item: Value = serde_json::from_str(line).unwrap();
            assert_eq!(find_item(item["defindex"].as_u64().unwrap()), Some(item));
        }
        assert_eq!(find_item(0), None);
        assert_eq!(find_item(u64::MAX), None);
    }

    #[test]
    fn follows_the_general_choice_unless_there_is_an_own_one() {
        let enabled = |settings: Value| {
            let settings = Settings::new(settings.as_object().unwrap().clone());
            is_enabled(&Streamer { settings, ..Streamer::default() }, SETTING)
        };
        assert!(enabled(json!({})));
        assert!(!enabled(json!({ "autoOptInNewFeatures": false })));
        assert!(enabled(json!({ "autoOptInNewFeatures": false, "cosmeticsAnnounce": true })));
        assert!(!enabled(json!({ "cosmeticsAnnounce": false })));
    }
}
