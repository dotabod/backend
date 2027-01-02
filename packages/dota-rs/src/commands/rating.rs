//! Commands that correct the streamer's MMR. Port of `fixdbl.ts`, `fixparty.ts` and `mmr=.ts`.

use dotabod_common::database::Database;
use serde_json::{json, Value};

use super::answers::{Ask, FEATURES_URL};
use super::control::{State, Step};
use super::history::matches_url;
use super::number::parse_number;
use super::table::Action;
use crate::record::{PARTY_MMR, SOLO_MMR};

const HIGHEST: f64 = 20_000.0;

/// A new MMR for the streamer.
#[derive(Clone, Debug, PartialEq)]
pub struct Rating {
    pub current: f64,
    pub new: f64,
    pub steam_id: Option<u32>,
    pub tell_chat: bool,
    /// Whether it also applies without a current MMR or a Steam account.
    pub force: bool,
}

/// `None` for other commands.
pub async fn steps(
    action: Action,
    ask: &Ask<'_>,
    state: State<'_>,
    database: &Database,
) -> Option<Vec<Step>> {
    match action {
        Action::Fixdbl | Action::Fixparty => Some(fix(action, ask, state, database).await),
        Action::Setmmr => Some(set(ask)),
        _ => None,
    }
}

async fn fix(action: Action, ask: &Ask<'_>, state: State<'_>, database: &Database) -> Vec<Step> {
    let reply = |key: &str, options: Value| Step::Say { text: ask.t(key, options), reply: true };
    let query = [
        ("select", "won,is_party,id,is_doubledown"),
        ("userId", &*format!("eq.{}", ask.streamer.token)),
        ("won", "not.is.null"),
        ("order", "created_at.desc"),
        ("limit", "1"),
    ];
    let matches = database.select("matches", &query).await.unwrap_or_default();
    let Some(last) = matches.first() else {
        return vec![reply("noLastMatch", json!({ "emote": "PauseChamp" }))];
    };
    let [won, party, double] = ["won", "is_party", "is_doubledown"].map(|key| last[key] == true);
    let (context, change, column) = if action == Action::Fixdbl {
        let change = if party { PARTY_MMR } else { SOLO_MMR };
        let change = if won == double { -change } else { change };
        (if double { "single" } else { "double" }, change, json!({ "is_doubledown": !double }))
    } else {
        let change = if double { PARTY_MMR } else { PARTY_MMR / 2.0 };
        let change = if won == party { change } else { -change };
        (if party { "solo" } else { "party" }, change, json!({ "is_party": !party }))
    };
    let url = matches_url(&ask.streamer.name).unwrap_or_default();
    let current = ask.streamer.mmr;
    vec![
        reply("toggleMatch", json!({ "context": context, "url": url })),
        Step::Rate(Rating {
            current,
            new: current + change,
            steam_id: ask.streamer.steam_id,
            tell_chat: !state.live,
            force: false,
        }),
        Step::UpdateMatch {
            id: last["id"].as_str().unwrap_or_default().to_owned(),
            columns: column,
        },
    ]
}

fn set(ask: &Ask<'_>) -> Vec<Step> {
    let reply = |key: &str, options: Value| Step::Say { text: ask.t(key, options), reply: true };
    let typed = |index: usize| ask.args.get(index).filter(|typed| !typed.is_empty());
    let new = typed(0).and_then(|typed| parse_number(typed));
    let Some(new) = new.filter(|new| (0.0..=HIGHEST).contains(new)) else {
        return vec![reply("invalidMmr", json!({}))];
    };
    let rate = |current: f64, steam_id: Option<u32>| {
        Step::Rate(Rating { current, new, steam_id, tell_chat: true, force: true })
    };
    let streamer = ask.streamer;
    if let Some(typed) = typed(1) {
        let wanted = parse_number(typed);
        let account = streamer.accounts.iter().find(|own| Some(f64::from(own.steam_id)) == wanted);
        return vec![match account {
            Some(account) => rate(account.mmr, Some(account.steam_id)),
            None => Step::Say { text: ask.no_steam_account(), reply: true },
        }];
    }
    match (streamer.accounts.as_slice(), streamer.steam_id) {
        ([], steam_id) => vec![rate(streamer.mmr, steam_id)],
        ([only], _) => vec![rate(streamer.mmr, Some(only.steam_id))],
        (_, None) => vec![Step::Say { text: ask.no_steam_account(), reply: true }],
        (_, Some(steam_id)) => {
            let options = json!({ "steamId": steam_id, "url": FEATURES_URL });
            vec![reply("updateMmrMulti", options), rate(streamer.mmr, Some(steam_id))]
        }
    }
}
