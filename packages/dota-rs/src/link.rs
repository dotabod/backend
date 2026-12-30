//! Finds out which Steam account the streamer plays on, and stores new ones. Port of the account
//! half of `gsi-handler.ts`.

use std::sync::Arc;
use std::time::Duration;

use dotabod_common::{database, log, time};
use jiff::Timestamp;
use serde_json::{json, Value};

use tokio::time::Instant;

use crate::app::App;
use crate::channel::Channel;
use crate::game::MultiAccount;
use crate::packet::to_number;
use crate::ranks::MedalRequest;
use crate::streamer::SteamAccount;

const FIRST_STEAM_ID: u64 = 76_561_197_960_265_728;
/// How long to wait before asking again whether an account still belongs to someone else.
const CHECK_EVERY: Duration = Duration::from_secs(30);

impl App {
    /// Called for every packet, because the streamer can switch accounts at any time.
    pub(crate) async fn link_account(self: &Arc<Self>, channel: &Arc<Channel>) {
        let view = channel.view();
        let steam_id = view.text(&["player", "steamid"]).and_then(|id| id.parse::<u64>().ok());
        let steam_id = steam_id.and_then(|id| u32::try_from(id.checked_sub(FIRST_STEAM_ID)?).ok());
        let Some(steam_id) = steam_id.filter(|id| *id != 0) else {
            return;
        };
        let now = Instant::now();
        let known = view.streamer.accounts.iter().find(|account| account.steam_id == steam_id);
        if let Some(mmr) = known.map(|account| account.mmr) {
            let sends_medal = channel.update(|state| {
                // Changing the streamer copies them, so only do it when something differs.
                if (state.streamer().steam_id, state.streamer().mmr) != (Some(steam_id), mmr) {
                    let streamer = state.streamer_mut();
                    streamer.steam_id = Some(steam_id);
                    streamer.mmr = mmr;
                }
                let was_blocked = state.game.multi_account.take().is_some();
                let last = state.game.medal.as_ref();
                was_blocked || MedalRequest::is_due(last, Some(steam_id), mmr, now)
            });
            if sends_medal {
                self.send_medal(channel);
            }
            return;
        }
        let may_start = channel.update(|state| {
            let blocked = state.game.multi_account.filter(|other| other.steam_id == steam_id);
            let is_recent = blocked.is_some_and(|other| now - other.checked_at < CHECK_EVERY);
            !is_recent && !std::mem::replace(&mut state.game.linking, true)
        });
        if !may_start {
            return;
        }
        let name = view.text(&["player", "name"]);
        if let Err(error) = self.link_new_account(channel, steam_id, name).await {
            let fields = json!({ "error": error.to_string(), "name": view.streamer.name });
            log::error("Error in updateSteam32Id", fields);
        }
        channel.update(|state| state.game.linking = false);
    }

    async fn link_new_account(
        self: &Arc<Self>,
        channel: &Arc<Channel>,
        steam_id: u32,
        name: Option<&str>,
    ) -> Result<(), database::Error> {
        let block = || {
            let blocked = MultiAccount { steam_id, checked_at: Instant::now() };
            channel.update(|state| state.game.multi_account = Some(blocked));
        };
        let account_is = format!("eq.{steam_id}");
        let query =
            [("steam32Id", account_is.as_str()), ("select", "id,userId,mmr,connectedUserIds")];
        let found = match self.database.select("steam_accounts", &query).await {
            Ok(rows) => rows.into_iter().next(),
            Err(error) => {
                if channel.view().multi_account {
                    block();
                }
                return Err(error);
            }
        };
        let token = &*channel.token;
        let streamer = channel.view().streamer;
        let mmr = match &found {
            Some(row) if row["userId"] == token => row["mmr"].as_f64().unwrap_or_default(),
            Some(row) => {
                block();
                return self.note_sharing(row, token).await;
            }
            // Before the first account, the MMR is kept on the user.
            None => {
                let mmr = if streamer.accounts.is_empty() { streamer.mmr } else { 0.0 };
                log::info("[STEAM32ID] Adding steam32Id", json!({ "name": streamer.name }));
                let row = json!({
                    "mmr": to_number(mmr), "name": name, "steam32Id": steam_id, "userId": token
                });
                // Someone else can claim the account at the same moment.
                self.database.insert("steam_accounts", &row).await.inspect_err(|_| block())?;
                mmr
            }
        };
        let user = format!("eq.{token}");
        let changes =
            json!({ "mmr": 0, "steam32Id": null, "updated_at": time::iso(Timestamp::now()) });
        let query = [("id", user.as_str()), ("select", "id")];
        if let Err(error) = self.database.update("users", &query, &changes).await {
            log::error("Error in updateSteam32Id", json!({ "error": error.to_string() }));
        }
        channel.update(|state| {
            state.game.multi_account = None;
            let streamer = state.streamer_mut();
            streamer.steam_id = Some(steam_id);
            streamer.mmr = mmr;
            if streamer.accounts.iter().all(|account| account.steam_id != steam_id) {
                streamer.accounts.push(SteamAccount {
                    steam_id,
                    mmr,
                    leaderboard_rank: None,
                    has_name: name.is_some(),
                });
            }
        });
        if found.is_none() {
            self.send_medal(channel);
        }
        Ok(())
    }

    /// Adds the user to those who also play on the account, for the dashboard.
    async fn note_sharing(&self, account: &Value, token: &str) -> Result<(), database::Error> {
        let mut users = account["connectedUserIds"].as_array().cloned().unwrap_or_default();
        if !users.iter().any(|user| user == token) {
            users.push(token.into());
        }
        let id = format!("eq.{}", account["id"].as_str().unwrap_or_default());
        let query = [("id", id.as_str()), ("select", "id")];
        let changes =
            json!({ "connectedUserIds": users, "updated_at": time::iso(Timestamp::now()) });
        self.database.update("steam_accounts", &query, &changes).await.map(drop)
    }
}
