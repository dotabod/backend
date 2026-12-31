//! Profile cards with the rank of a player. Port of `card-cache.ts` and the card half of
//! `steam.ts`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::try_join_all;
use mongodb::bson::{doc, Bson, DateTime, Document};
use serde_json::Value;
use tokio::time::{sleep, timeout};

use crate::js;
use crate::proto::{gcmsg, GetProfileCard, ProfileCard};
use crate::session::Steam;
use crate::store::Store;
use crate::ttl_cache::{Lookups, TtlCache, CAPACITY, KEEP_FOR};

const ANSWER_WITHIN: Duration = Duration::from_secs(1);
const RETRIES: u32 = 10;
const RETRY_AFTER: Duration = Duration::from_secs(1);
/// Marks a card that could not be loaded. Such a card is not saved.
const UNKNOWN_RANK: i32 = -10;

pub struct Cards {
    steam: Steam,
    store: Arc<Store>,
    recent: Arc<Mutex<TtlCache<Arc<ProfileCard>>>>,
    lookups: Lookups<u32, Option<Arc<ProfileCard>>>,
    /// Without a unique index, MongoDB can add a card twice if it is saved twice at once.
    saves: Lookups<u32, Result<Document, String>>,
}

impl Cards {
    pub fn new(steam: Steam, store: Arc<Store>) -> Self {
        let recent = Arc::new(Mutex::new(TtlCache::new(CAPACITY)));
        Self { steam, store, recent, lookups: Lookups::default(), saves: Lookups::default() }
    }

    /// Asks the Game Coordinator, unless it answered for this account lately.
    pub async fn get(&self, account: u32) -> Option<Arc<ProfileCard>> {
        {
            let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(card) = recent.get(account) {
                return Some(Arc::clone(card));
            }
        }
        let (steam, recent) = (self.steam.clone(), Arc::clone(&self.recent));
        let lookup = async move {
            let request = GetProfileCard { account_id: Some(account) };
            let answer = steam.ask(gcmsg::GET_PROFILE_CARD, &request);
            let card: Arc<ProfileCard> = Arc::new(timeout(ANSWER_WITHIN, answer).await.ok()??);
            let mut recent = recent.lock().unwrap_or_else(PoisonError::into_inner);
            recent.remove_expired();
            recent.insert(account, Arc::clone(&card));
            recent.enforce_capacity();
            Some(card)
        };
        self.lookups.run(account, lookup).await?
    }

    /// Uses saved cards where possible, and saves the others.
    pub async fn get_all(
        self: &Arc<Self>,
        accounts: &[Value],
        refresh: bool,
    ) -> Result<Vec<Bson>, String> {
        let ids: Vec<_> = accounts.iter().filter_map(account_id).collect();
        // Of several cards for one account the oldest counts, as in Node.
        let mut saved = HashMap::new();
        for card in self.store.cards(&ids).await? {
            let id = card.get("account_id").and_then(js::as_number);
            if let Some(id) = id.filter(|_| !refresh && is_fresh(&card, DateTime::now())) {
                saved.insert(id as u32, card);
            } else if let Some(id) = id {
                saved.remove(&(id as u32));
            }
        }
        let cards = accounts.iter().map(|account| {
            let id = account_id(account);
            let saved = id.and_then(|id| saved.get(&id).cloned());
            async move {
                match (saved, id) {
                    (Some(card), _) => Ok(js::from_database(Bson::Document(card))),
                    (None, Some(id)) => {
                        let card = self.saves.run(id, Arc::clone(self).fetch_and_save(id)).await;
                        Ok(card.unwrap_or_else(|| Ok(unknown(js::number(f64::from(id)))))?.into())
                    }
                    (None, None) => Ok(unknown(js::from_json(account.clone())).into()),
                }
            }
        });
        try_join_all(cards).await
    }

    async fn fetch_and_save(self: Arc<Self>, account: u32) -> Result<Document, String> {
        let account_number = js::number(f64::from(account));
        let Some(card) = self.get_with_retries(account).await else {
            return Ok(unknown(account_number));
        };
        let mut card = js::document(&*card);
        card.insert("account_id", account_number);
        card.insert("createdAt", DateTime::now());
        for rank in ["leaderboard_rank", "rank_tier"] {
            if card.get(rank) == Some(&Bson::Null) {
                card.insert(rank, 0);
            }
        }
        self.store.save_card(account, &card).await?;
        Ok(card)
    }

    async fn get_with_retries(&self, account: u32) -> Option<Arc<ProfileCard>> {
        for _ in 0..RETRIES {
            if let Some(card) = self.get(account).await {
                return Some(card);
            }
            sleep(RETRY_AFTER).await;
        }
        self.get(account).await
    }
}

/// Zero and anything that is not a number stands for an unknown player.
pub fn account_id(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|id| u32::try_from(id).ok()).filter(|id| *id != 0)
}

fn unknown(account_id: Bson) -> Document {
    doc! {
        "leaderboard_rank": 0,
        "rank_tier": UNKNOWN_RANK,
        "account_id": account_id,
        "createdAt": DateTime::now(),
    }
}

/// Cards from before the number of games was known count as old.
fn is_fresh(card: &Document, now: DateTime) -> bool {
    let is_number = |key| card.get(key).and_then(js::as_number).is_some_and(f64::is_finite);
    let age = |at: &DateTime| now.timestamp_millis() - at.timestamp_millis();
    is_number("rank_tier")
        && is_number("lifetime_games")
        && card.get_datetime("createdAt").is_ok_and(|at| age(at) < KEEP_FOR.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn asks_again_for_missing_invalid_and_old_cards() {
        let now = DateTime::from_millis(1_798_623_566_705);
        let ago = |minutes: i64| DateTime::from_millis(now.timestamp_millis() - minutes * 60_000);
        let card = |minutes| {
            doc! { "createdAt": ago(minutes), "lifetime_games": 17_003, "rank_tier": 80 }
        };
        let without = |key: &str, value: Bson| {
            let mut card = card(1);
            card.insert(key, value);
            card
        };
        assert!(is_fresh(&card(1), now));
        for old in [
            card(10),
            card(11),
            without("rank_tier", f64::NAN.into()),
            without("lifetime_games", Bson::Null),
            without("createdAt", "yesterday".into()),
        ] {
            assert!(!is_fresh(&old, now), "{old}");
        }
    }

    #[test]
    fn reads_only_real_accounts() {
        let values = [json!(7), json!(4_294_967_295_u32), json!(0), json!(-1), json!(null)];
        let expected = [Some(7), Some(u32::MAX), None, None, None];
        assert_eq!(values.each_ref().map(account_id), expected);
        assert_eq!(
            [json!("7"), json!(1.5), json!(1_u64 << 32)].each_ref().map(account_id),
            [None; 3]
        );
    }
}
