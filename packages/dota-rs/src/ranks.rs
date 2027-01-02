//! Medals, MMR and leaderboard places. Port of `ranks.ts`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dotabod_common::{database, log};
use serde_json::{json, Value};

use tokio::time::Instant;

use crate::app::App;
use crate::channel::Channel;
use crate::error::Error;
use crate::record::SOLO_MMR;

const MEDALS: [&str; 7] =
    ["Herald", "Guardian", "Crusader", "Archon", "Legend", "Ancient", "Divine"];
const STARS: u32 = 5;
/// MMR per star, which is more in the last medal.
const STAR: u32 = 154;
const DIVINE_STAR: u32 = 200;
const DIVINE_START: u32 = STAR * STARS * 6;
/// From here on the rank is Immortal.
const HIGHEST: u32 = DIVINE_START + DIVINE_STAR * STARS - 1;
const IMMORTAL_TIER: u32 = 80;

const STEAM_TIMEOUT: Duration = Duration::from_secs(10);
/// The standing is asked again after each match, so this only limits how far it drifts meanwhile.
const STANDING_SECONDS: u64 = 30 * 60;
const MEDAL_EVERY: Duration = Duration::from_secs(60);
const MEDAL_RETRY: Duration = Duration::from_secs(10);
const PROFILE_FOR: Duration = Duration::from_secs(30 * 60);
/// Someone without a rank may be setting it up right now.
const NO_PROFILE_FOR: Duration = Duration::from_secs(30);

/// One star of a medal, counted from 0 for Herald 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Star(u32);

impl Star {
    const COUNT: u32 = STARS * MEDALS.len() as u32;

    fn of_mmr(mmr: f64) -> Option<Self> {
        (0..Self::COUNT).map(Self).find(|star| mmr <= f64::from(star.range().1))
    }

    fn of_tier(tier: u32) -> Option<Self> {
        let (medal, star) = (tier / 10, (tier % 10).min(STARS));
        let is_valid = (1..=MEDALS.len() as u32).contains(&medal) && star > 0;
        is_valid.then(|| Self((medal - 1) * STARS + star - 1))
    }

    fn tier(self) -> u32 {
        (self.0 / STARS + 1) * 10 + self.0 % STARS + 1
    }

    /// The lowest and highest MMR.
    fn range(self) -> (u32, u32) {
        let start = STAR * self.0;
        if start < DIVINE_START {
            return (start, start + STAR - 1);
        }
        let start = DIVINE_START + DIVINE_STAR * (self.0 - STARS * 6);
        (start, start + DIVINE_STAR - 1)
    }

    pub fn title(self) -> String {
        let medal = MEDALS.get((self.0 / STARS) as usize).copied().unwrap_or_default();
        format!("{medal}☆{}", self.0 % STARS + 1)
    }

    fn to_json(self) -> Value {
        let image = format!("{}.png", self.tier());
        json!({ "image": image, "range": self.range(), "title": self.title() })
    }
}

/// What the medal overlay shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Rank {
    Medal {
        mmr: f64,
        star: Star,
    },
    Immortal {
        mmr: f64,
        /// The place on the leaderboard.
        standing: Option<f64>,
        /// Steam did not answer, so the standing is unknown.
        lookup_failed: bool,
    },
}

impl Rank {
    /// The JSON the overlay expects.
    pub fn to_json(&self) -> Value {
        match *self {
            Self::Medal { mmr, star } => {
                let (next_mmr, wins) = next_rank(mmr, star);
                let mut medal = json!({
                    "mmr": mmr,
                    "mmrToNextRank": next_mmr - mmr,
                    "myRank": star.to_json(),
                    "nextMMR": next_mmr,
                    "winsToNextRank": wins,
                });
                if star.0 + 1 < Star::COUNT {
                    medal["nextRank"] = Star(star.0 + 1).to_json();
                }
                medal
            }
            Self::Immortal { mmr, standing, lookup_failed } => {
                let mut rank =
                    json!({ "mmr": mmr, "myRank": leader_rank(standing), "standing": standing });
                if lookup_failed {
                    rank["lookupFailed"] = json!(true);
                }
                rank
            }
        }
    }
}

/// The MMR of the next star, and how many wins it takes to get there.
fn next_rank(mmr: f64, star: Star) -> (f64, f64) {
    let next = (star.range().1 + 1).min(HIGHEST);
    (f64::from(next), ((f64::from(next) - mmr) / SOLO_MMR).ceil())
}

fn leader_rank(standing: Option<f64>) -> Value {
    let (range, image) = match standing {
        Some(place) if place <= 1.0 => ([1, 1], "92.png"),
        Some(place) if place <= 10.0 => ([2, 10], "92.png"),
        Some(place) if place <= 100.0 => ([11, 100], "91.png"),
        Some(place) if place <= 1000.0 => ([101, 1000], "80.png"),
        _ => ([1001, 100_000], "80.png"),
    };
    json!({ "image": image, "range": range, "sparklingEffect": range[1] <= 1000 })
}

/// The middle of the MMR range of a medal such as 53, which is Legend 3.
pub fn tier_to_mmr(tier: u32) -> f64 {
    if tier > 77 {
        // An Immortal without a standing is probably close to the start.
        return 6000.0;
    }
    Star::of_tier(tier).map_or(0.0, |star| {
        let (low, high) = star.range();
        f64::from(low + high) / 2.0
    })
}

pub fn mmr_to_tier(mmr: f64) -> u32 {
    if mmr <= 0.0 {
        return 0;
    }
    if mmr >= f64::from(HIGHEST) {
        return IMMORTAL_TIER;
    }
    Star::of_mmr(mmr).map_or(0, Star::tier)
}

/// Such as `Legend☆3`.
pub fn title(tier: u32) -> String {
    match tier {
        0 => "Uncalibrated".to_owned(),
        78.. => "Immortal".to_owned(),
        _ => Star::of_tier(tier).map_or_else(|| "Unknown".to_owned(), Star::title),
    }
}

/// The rank of a viewer who also uses Dotabod.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    pub tier: u32,
    /// Zero if they are not on the leaderboard.
    pub leaderboard_rank: u32,
}

/// Ranks of viewers, by lowercase name, and until when they count.
#[derive(Default)]
pub struct Profiles(Mutex<HashMap<String, (Option<Profile>, Instant)>>);

impl Profiles {
    fn get(&self, name: &str, now: Instant) -> Option<Option<Profile>> {
        let profiles = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        profiles.get(name).filter(|(_, until)| now < *until).map(|(profile, _)| *profile)
    }

    fn set(&self, name: String, profile: Option<Profile>, now: Instant) {
        let has_rank = profile.is_some_and(|p| p.tier > 0 || p.leaderboard_rank > 0);
        let until = now + if has_rank { PROFILE_FOR } else { NO_PROFILE_FOR };
        let mut profiles = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        profiles.retain(|_, (_, until)| now < *until);
        profiles.insert(name, (profile, until));
    }
}

/// A medal on its way to the overlay.
#[derive(Clone, Copy)]
pub struct MedalRequest {
    number: u64,
    steam_id: Option<u32>,
    mmr: f64,
    refresh_at: Instant,
}

impl MedalRequest {
    /// Whether the medal for this account was not requested lately.
    pub fn is_due(last: Option<&Self>, steam_id: Option<u32>, mmr: f64, now: Instant) -> bool {
        last.is_none_or(|last| {
            last.steam_id != steam_id || last.mmr != mmr || now >= last.refresh_at
        })
    }
}

impl App {
    /// `None` without MMR. With `fresh`, asks Steam instead of using a recent answer.
    pub async fn rank(
        &self,
        mmr: f64,
        steam_id: Option<u32>,
        fresh: bool,
    ) -> Result<Option<Rank>, Error> {
        if mmr.is_nan() || mmr <= 0.0 {
            return Ok(None);
        }
        if mmr < f64::from(HIGHEST) {
            return Ok(Star::of_mmr(mmr).map(|star| Rank::Medal { mmr, star }));
        }
        let immortal = |standing, lookup_failed| Rank::Immortal { mmr, standing, lookup_failed };
        let Some(steam_id) = steam_id else {
            return Ok(Some(immortal(None, false)));
        };
        let key = format!("{steam_id}:medal");
        let stored = if fresh { None } else { self.store.get_json(&key).await? };
        if let Some(stored) = stored {
            return Ok(Some(Rank::Immortal {
                mmr: stored["mmr"].as_f64().unwrap_or(mmr),
                standing: stored["standing"].as_f64(),
                lookup_failed: false,
            }));
        }
        let card = self.steam.request("getCard", [json!(steam_id)], STEAM_TIMEOUT).await;
        let standing =
            card.ok().and_then(|mut card| Some(card.get_mut("leaderboard_rank")?.take()));
        let rank = match standing {
            Some(Value::Null) => return Ok(Some(immortal(None, false))),
            Some(Value::Number(place)) if place.as_f64() == Some(0.0) => {
                return Ok(Some(immortal(None, false)));
            }
            Some(Value::Number(place)) => immortal(place.as_f64(), false),
            _ => return Ok(Some(immortal(None, true))),
        };
        let saved = async {
            self.store.set_json(&key, &rank.to_json()).await?;
            self.store.expire(&key, STANDING_SECONDS).await
        };
        let failed = saved.await.is_err();
        Ok(Some(if failed { immortal(None, true) } else { rank }))
    }

    /// The answer to `!mmr`. `None` without MMR.
    pub async fn describe_rank(
        &self,
        locale: &str,
        mmr: f64,
        steam_id: Option<u32>,
        show_mmr: bool,
    ) -> Result<Option<String>, Error> {
        let Some(rank) = self.rank(mmr, steam_id, false).await? else {
            return Ok(None);
        };
        let star = match rank {
            Rank::Medal { star, .. } => star,
            Rank::Immortal { standing, .. } => {
                let mut parts = Vec::new();
                if show_mmr {
                    parts.push(format!("{mmr} MMR"));
                }
                parts.push("Immortal".to_owned());
                parts.extend(standing.filter(|n| *n != 0.0).map(|place| format!("#{place}")));
                return Ok(Some(parts.join(" · ")));
            }
        };
        if !show_mmr {
            return Ok(Some(star.title()));
        }
        let (next_mmr, wins) = next_rank(mmr, star);
        let i18n = self.translations();
        let next_at = i18n.t(locale, "rank.nextRankAt", &Value::Null);
        let count = if next_mmr - mmr <= SOLO_MMR { 1.0 } else { wins };
        let next_in =
            i18n.t(locale, "rank.nextRankIn", &json!({ "count": count, "emote": "peepoClap" }));
        let separator = if count == 1.0 { " · " } else { " " };
        Ok(Some(format!("{mmr} · {} · {next_at} {next_mmr}{separator}{next_in}", star.title())))
    }

    /// The rank of the Dotabod user with this Twitch name. Remembered for up to 30 minutes.
    pub async fn rank_profile(&self, name: &str) -> Option<Profile> {
        let key = name.to_lowercase();
        let now = Instant::now();
        if let Some(known) = self.profiles.get(&key, now) {
            return known;
        }
        let profile = self.load_profile(name).await.unwrap_or_else(|error| {
            let fields = json!({ "error": error.to_string() });
            log::error("Error fetching Dotabod rank profile:", fields);
            None
        });
        self.profiles.set(key, profile, now);
        profile
    }

    async fn load_profile(&self, name: &str) -> Result<Option<Profile>, database::Error> {
        let has_name = format!("ilike.{name}");
        let query = [("select", "id,steam32Id"), ("name", has_name.as_str()), ("limit", "2")];
        let users = self.database.select("users", &query).await?;
        // The name is a pattern in which `_` stands for any letter, so it can match several users.
        let [user] = users.as_slice() else {
            return Ok(None);
        };
        let owner = match user["steam32Id"].as_u64().filter(|id| *id != 0) {
            Some(id) => ("steam32Id", format!("eq.{id}")),
            None => ("userId", format!("eq.{}", user["id"].as_str().unwrap_or_default())),
        };
        let query = [
            ("select", "leaderboard_rank,mmr"),
            (owner.0, owner.1.as_str()),
            ("order", "mmr.desc"),
            ("limit", "1"),
        ];
        let accounts = self.database.select("steam_accounts", &query).await?;
        Ok(accounts.first().map(|account| {
            let place = account["leaderboard_rank"].as_u64().unwrap_or_default();
            Profile {
                tier: mmr_to_tier(account["mmr"].as_f64().unwrap_or_default()),
                leaderboard_rank: place.try_into().unwrap_or_default(),
            }
        }))
    }

    /// Sends the streamer's medal to their overlays.
    pub fn send_medal(self: &Arc<Self>, channel: &Arc<Channel>) {
        let request = channel.update(|state| {
            let (steam_id, mmr) = (state.streamer().steam_id, state.streamer().mmr);
            let number = state.game.medal.map_or(0, |last| last.number + 1);
            let refresh_at = Instant::now() + MEDAL_EVERY;
            let request = MedalRequest { number, steam_id, mmr, refresh_at };
            state.game.medal = Some(request);
            request
        });
        let (app, channel) = (Arc::clone(self), Arc::clone(channel));
        tokio::spawn(async move {
            let rank = app.rank(request.mmr, request.steam_id, false).await;
            let failed =
                matches!(rank, Err(_) | Ok(Some(Rank::Immortal { lookup_failed: true, .. })));
            let is_latest = channel.update(|state| {
                let latest = state.game.medal.as_mut();
                let Some(latest) = latest.filter(|latest| latest.number == request.number) else {
                    return false;
                };
                if failed {
                    latest.refresh_at = Instant::now() + MEDAL_RETRY;
                }
                true
            });
            match rank {
                Ok(rank) if is_latest => {
                    let medal = rank.as_ref().map(Rank::to_json);
                    app.overlays.send(&channel.token, "update-medal", &medal);
                }
                Err(error) if app.store.is_ready() => {
                    let fields = json!({ "e": error.to_string() });
                    log::error("[MMR] emitBadgeUpdate Error getting rank detail", fields);
                }
                _ => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_between_medals_and_mmr() {
        for (mmr, tier, name) in [
            (1.0, 11, "Herald☆1"),
            (153.0, 11, "Herald☆1"),
            (154.0, 12, "Herald☆2"),
            (3500.0, 53, "Legend☆3"),
            (4619.0, 65, "Ancient☆5"),
            (4620.0, 71, "Divine☆1"),
            (5618.0, 75, "Divine☆5"),
            (5619.0, 80, "Immortal"),
        ] {
            assert_eq!((mmr_to_tier(mmr), title(tier).as_str()), (tier, name), "{mmr}");
        }
        assert_eq!((mmr_to_tier(0.0), title(0).as_str()), (0, "Uncalibrated"));
        assert_eq!((tier_to_mmr(53), tier_to_mmr(57), tier_to_mmr(0)), (3464.5, 3772.5, 0.0));
        assert_eq!((tier_to_mmr(80), title(50).as_str()), (6000.0, "Unknown"));
    }

    #[test]
    fn tells_the_overlay_what_the_next_medal_takes() {
        let medal = Rank::Medal { mmr: 150.0, star: Star(0) }.to_json();
        assert_eq!((&medal["nextMMR"], &medal["winsToNextRank"]), (&json!(154.0), &json!(1.0)));
        assert_eq!(medal["nextRank"]["image"], "12.png");
        let last = Rank::Medal { mmr: 5600.0, star: Star(34) }.to_json();
        assert_eq!((&last["nextMMR"], last.get("nextRank")), (&json!(5619.0), None));
    }

    #[test]
    fn refreshes_an_unchanged_medal_once_a_minute() {
        let now = Instant::now();
        let last = MedalRequest {
            number: 1,
            steam_id: Some(7),
            mmr: 8000.0,
            refresh_at: now + MEDAL_EVERY,
        };
        let is_due = |id, mmr, now| MedalRequest::is_due(Some(&last), Some(id), mmr, now);
        assert!(!is_due(7, 8000.0, now + MEDAL_EVERY - Duration::from_millis(1)));
        assert!(is_due(7, 8000.0, now + MEDAL_EVERY));
        assert!(is_due(7, 8100.0, now) && is_due(8, 8000.0, now));
        assert!(MedalRequest::is_due(None, Some(7), 8000.0, now));
    }
}
