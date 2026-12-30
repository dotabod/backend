//! Stores a new MMR and tells chat about it. Port of `update-mmr.ts`.

use std::sync::Arc;

use dotabod_common::{log, time};
use jiff::Timestamp;
use serde_json::json;

use crate::accounts::Who;
use crate::app::App;
use crate::chat::Asked;
use crate::error::Error;
use crate::packet::to_number;
use crate::record::{PARTY_MMR, SOLO_MMR};
use crate::streamer::{Gate, Streamer};

const HIGHEST: f64 = 20_000.0;

pub struct MmrChange<'a> {
    pub token: &'a str,
    /// Without one the MMR is kept on the user until an account is linked.
    pub steam_id: Option<u32>,
    pub current: f64,
    /// Anything outside of 0 to 20000 becomes 0, which means uncalibrated.
    pub new: f64,
    /// Also sets the MMR of an uncalibrated account.
    pub force: bool,
    /// Tells chat about it, as an answer to this.
    pub tell_chat: Option<Asked<'a>>,
}

impl App {
    pub async fn update_mmr(self: &Arc<Self>, change: MmrChange<'_>) -> Result<(), Error> {
        let MmrChange { token, steam_id, current, new, force, tell_chat } = change;
        if (current == 0.0 || current.is_nan()) && !force {
            return Ok(());
        }
        let mmr = if new > 0.0 && new <= HIGHEST { new } else { 0.0 };
        if mmr == 0.0 {
            log::info("Invalid mmr, forcing to 0", json!({ "mmr": new }));
        }
        let store_on_user = |token: &str, mmr: f64| {
            let user = format!("eq.{token}");
            let row = json!({ "mmr": to_number(mmr), "updated_at": time::iso(Timestamp::now()) });
            async move {
                let query = [("id", user.as_str()), ("select", "id")];
                self.database.update("users", &query, &row).await
            }
        };
        let owner = match steam_id {
            None if token.is_empty() => {
                log::info(
                    "[UPDATE MMR] No token id provided, will not update user table",
                    json!({}),
                );
                return Ok(());
            }
            None => {
                store_on_user(token, mmr).await?;
                token.to_owned()
            }
            Some(steam_id) => {
                let account = format!("eq.{steam_id}");
                let query = [("steam32Id", account.as_str()), ("select", "userId")];
                let row =
                    json!({ "mmr": to_number(mmr), "updated_at": time::iso(Timestamp::now()) });
                let accounts = self.database.update("steam_accounts", &query, &row).await?;
                let owner = accounts.first().and_then(|account| account["userId"].as_str());
                let Some(owner) = owner.filter(|owner| !owner.is_empty()) else {
                    let message = "[UPDATE MMR] No token found, will not update user table";
                    log::info(message, json!({}));
                    return Ok(());
                };
                store_on_user(owner, 0.0).await?;
                owner.to_owned()
            }
        };
        let Some(channel) = self.channels.get(Who::Token(&owner)) else {
            return Ok(());
        };
        // Applied now, because the next change may come before the database reports this one.
        channel.update(|state| {
            let streamer = state.streamer_mut();
            let account = streamer.accounts.iter_mut().find(|one| Some(one.steam_id) == steam_id);
            if let Some(account) = account {
                account.mmr = mmr;
            }
            if steam_id.is_none() || streamer.steam_id == steam_id {
                streamer.mmr = mmr;
            }
        });
        if let Some(asked) = tell_chat {
            self.tell_new_mmr(&channel.view().streamer, asked, mmr, current);
        }
        Ok(())
    }

    fn tell_new_mmr(self: &Arc<Self>, streamer: &Streamer, asked: Asked<'_>, mmr: f64, old: f64) {
        let is_wanted = ["mmr-tracker", "tellChatNewMMR"].iter().all(|key| streamer.is_on(key));
        if !is_wanted || !streamer.may_say(Gate::None) || mmr == 0.0 {
            return;
        }
        let change = mmr - old;
        if change == 0.0 {
            let text = self.t(streamer, "updateMmrNoChange", json!({ "mmr": mmr }));
            self.reply(streamer, asked, &[text]);
            return;
        }
        // A change of this size is most likely a match that viewers are still watching.
        let is_match = [PARTY_MMR, SOLO_MMR].contains(&change.abs());
        let options = json!({
            "context": if is_match { "auto" } else { "manual" },
            "delta": format!("{change:+}"),
            "mmr": mmr,
        });
        let text = self.t(streamer, "updateMmr", options);
        if is_match {
            self.say_later(streamer, asked.command_id, text);
        } else {
            self.reply(streamer, asked, &[text]);
        }
    }
}
