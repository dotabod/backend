//! Wins and losses of the current stream or a chosen period. Port of `get-wl.ts` and
//! `win-loss-window.ts`.

use std::sync::Arc;

use dotabod_common::{database, log, time};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde_json::{json, Value};

use crate::accounts::Who;
use crate::app::App;
use crate::channel::Channel;
use crate::overlay_socket::Window;
use crate::streamer::Streamer;

pub const RANKED: i64 = 7;
pub const SOLO_MMR: f64 = 25.0;
pub const PARTY_MMR: f64 = 20.0;
/// When the streamer last started over with `!resetwl`.
pub const RESET_KEY: &str = "wlResetAt";

const DAY: SignedDuration = SignedDuration::from_hours(24);
const MAX_DAYS: f64 = 365.0;
/// The longest realistic stream.
const DEFAULT_SESSION: SignedDuration = SignedDuration::from_hours(12);

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Replaces the period from the settings.
    pub window: Window,
    /// Whether to mention the MMR won and lost.
    pub with_mmr: bool,
    /// Which kind of match to name first. `None` if it is unknown.
    pub ranked_first: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// The answer to `!wl`. `None` if the matches could not be read.
    pub message: Option<String>,
    /// The list the overlay expects.
    pub lines: Value,
    pub days: Option<u32>,
    /// The length of a challenge, which has a fixed start.
    pub days_total: Option<u32>,
}

/// When the current stream began, or twelve hours ago while it is offline.
pub fn session_start(streamer: &Streamer) -> Timestamp {
    streamer.stream_started.unwrap_or_else(|| Timestamp::now() - DEFAULT_SESSION)
}

/// Which matches count.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Period {
    start: Timestamp,
    /// The length of a rolling period. `None` for the current stream.
    days: Option<u32>,
    challenge: Option<Challenge>,
    /// A challenge from the settings is over, so the period fell back to the current stream.
    is_over: bool,
}

/// A number of days with a fixed start.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Challenge {
    elapsed: u32,
    total: u32,
}

impl Period {
    fn new(streamer: &Streamer, window: &Window, now: Timestamp) -> Self {
        let setting = |key| streamer.settings.get(key, streamer.subscription.as_ref());
        let days = window.days.unwrap_or_else(|| {
            let days = setting("wlStatsDays").as_f64()?;
            Some(days.trunc().clamp(1.0, MAX_DAYS) as u32)
        });
        let first_day = match &window.start {
            Some(day) => day.as_deref().and_then(first_day),
            None => setting("wlStatsStartDate").as_str().and_then(first_day),
        };
        let mut period = Self { start: now, days, challenge: None, is_over: false };
        if let (Some(total), Some(start)) = (days, first_day) {
            let elapsed = now.duration_since(start).as_secs().max(0) / DAY.as_secs();
            let elapsed = u32::try_from(elapsed).unwrap_or(u32::MAX);
            if elapsed < total {
                period.challenge = Some(Challenge { elapsed, total });
                period.start = start;
            } else {
                period.is_over = true;
                period.days = None;
            }
        }
        if period.challenge.is_none() {
            period.start = match period.days {
                Some(days) => now - DAY * days as i32,
                None => session_start(streamer),
            };
        }
        let reset = streamer.settings.stored(RESET_KEY).and_then(Value::as_str);
        let reset = reset.and_then(time::parse).filter(|at| *at <= now);
        period.start = reset.map_or(period.start, |at| at.max(period.start));
        period
    }

    /// How many days there are results for, which is less for someone who started lately.
    fn covered_days(&self, first_match: Option<Timestamp>, now: Timestamp) -> Option<u32> {
        if let Some(challenge) = self.challenge {
            return Some(challenge.elapsed);
        }
        let days = self.days?;
        let Some(first_match) = first_match else {
            return Some(days);
        };
        let day = |at: Timestamp| at.as_second().div_euclid(DAY.as_secs());
        let elapsed = u32::try_from(day(now) - day(first_match)).unwrap_or_default();
        Some(elapsed.clamp(1, days))
    }
}

/// Exactly YYYY-MM-DD, in UTC.
fn first_day(text: &str) -> Option<Timestamp> {
    let date: Date = text.parse().ok()?;
    let start = date.to_zoned(TimeZone::UTC).ok()?.timestamp();
    (date.to_string() == text).then_some(start)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Tally {
    won: i64,
    lost: i64,
    mmr: f64,
}

impl Tally {
    fn add(&mut self, won: bool, count: i64) {
        *(if won { &mut self.won } else { &mut self.lost }) += count;
    }

    fn is_empty(self) -> bool {
        self.won + self.lost == 0
    }

    /// Corrections can take away more than there is.
    fn without_negatives(self) -> Self {
        Self { won: self.won.max(0), lost: self.lost.max(0), ..self }
    }

    fn line(self, kind: &str) -> Value {
        json!({ "lose": self.lost, "type": kind, "win": self.won })
    }
}

/// Ranked and unranked results.
fn count(matches: &[Value], corrections: &[Value]) -> (Tally, Tally) {
    let (mut ranked, mut unranked) = (Tally::default(), Tally::default());
    for group in matches {
        let count = group["_count_won"].as_i64().unwrap_or_default();
        let won = group["won"] == true;
        if group["lobby_type"].as_i64() != Some(RANKED) {
            unranked.add(won, count);
            continue;
        }
        ranked.add(won, count);
        let each = if group["is_party"] == true { PARTY_MMR } else { SOLO_MMR };
        let doubled = if group["is_doubledown"] == true { 2.0 } else { 1.0 };
        ranked.mmr += count as f64 * each * doubled * if won { 1.0 } else { -1.0 };
    }
    for correction in corrections {
        let is_ranked = correction["lobby_type"].as_i64() == Some(RANKED);
        let tally = if is_ranked { &mut ranked } else { &mut unranked };
        tally.add(correction["won"] == true, correction["delta"].as_i64().unwrap_or_default());
    }
    (ranked.without_negatives(), unranked.without_negatives())
}

impl App {
    pub async fn record(&self, streamer: &Streamer, options: &Options) -> Record {
        let now = Timestamp::now();
        let period = Period::new(streamer, &options.window, now);
        let is_preview = options.window != Window::default();
        if period.is_over && !is_preview && !streamer.token.is_empty() {
            self.end_challenge(&streamer.token, now).await;
        }
        let days_total = period.challenge.map(|challenge| challenge.total);
        let nothing = |days| Record {
            message: None,
            lines: json!([Tally::default().line("U")]),
            days,
            days_total,
        };
        if streamer.twitch_id.is_empty() {
            return nothing(period.covered_days(None, now));
        }

        let start = time::iso(period.start);
        let (user, since) = (format!("eq.{}", streamer.token), format!("gte.{start}"));
        let arguments = json!({ "channel_id": streamer.twitch_id, "start_date": start });
        let corrections =
            [("select", "won,lobby_type,delta"), ("user_id", &user), ("created_at", &since)];
        let first_match = [
            ("select", "created_at"),
            ("userId", &user),
            ("won", "not.is.null"),
            ("lobby_type", "in.(0,7)"),
            ("created_at", &since),
            ("order", "created_at.asc"),
            ("limit", "1"),
        ];
        let is_rolling = period.days.is_some() && period.challenge.is_none();
        let first_match = async {
            if !is_rolling {
                return None;
            }
            let rows = self.database.select("matches", &first_match).await.ok()?;
            time::parse(rows.first()?["created_at"].as_str()?)
        };
        let (matches, corrections, first_match) = tokio::join!(
            self.database.call("get_grouped_bets", &arguments),
            self.database.select("win_loss_adjustments", &corrections),
            first_match,
        );
        let days = period.covered_days(first_match, now);
        let Ok(matches) = matches else {
            return nothing(days);
        };
        let (ranked, unranked) = count(&matches, &corrections.unwrap_or_default());
        let mut lines = Vec::new();
        if !ranked.is_empty() {
            lines.push(ranked.line("R"));
        }
        if !unranked.is_empty() || ranked.is_empty() {
            lines.push(unranked.line("U"));
        }
        let message = self.describe_record(streamer, options, (ranked, unranked), days, days_total);
        Record { message: Some(message), lines: lines.into(), days, days_total }
    }

    fn describe_record(
        &self,
        streamer: &Streamer,
        options: &Options,
        (ranked, unranked): (Tally, Tally),
        days: Option<u32>,
        days_total: Option<u32>,
    ) -> String {
        let part = |key: &str, tally: Tally| {
            let name = self.t(streamer, key, Value::Null);
            format!("{name} {} W - {} L", tally.won, tally.lost)
        };
        let mut parts = Vec::new();
        if !ranked.is_empty() {
            let mut text = part("ranked", ranked);
            if options.with_mmr {
                text += &format!(" | {:+} MMR", ranked.mmr as i64);
            }
            parts.push(text);
        }
        if !unranked.is_empty() {
            parts.push(part("unranked", unranked));
        }
        if options.ranked_first == Some(false) {
            parts.reverse();
        }
        if parts.is_empty() {
            parts.push("0 W - 0 L".to_owned());
        }
        parts.push(match (days, days_total) {
            (None, _) => self.t(streamer, "wl.statsWindow_stream", Value::Null),
            (Some(days), Some(total)) => {
                self.t(streamer, "wl.statsChallenge", json!({ "count": total, "elapsed": days }))
            }
            (Some(days), None) => self.t(streamer, "wl.statsWindow", json!({ "count": days })),
        });
        parts.join(" · ")
    }

    /// Goes back to counting each stream once a challenge is over.
    async fn end_challenge(&self, token: &str, now: Timestamp) {
        const KEYS: [&str; 2] = ["wlStatsDays", "wlStatsStartDate"];
        let rows: Vec<_> = KEYS
            .iter()
            .map(|key| {
                let updated_at = time::iso(now);
                json!({ "key": key, "updated_at": updated_at, "userId": token, "value": null })
            })
            .collect();
        let stored: Result<(), database::Error> =
            self.database.upsert("settings", "userId,key", &json!(rows)).await;
        if let Err(error) = stored {
            let fields = json!({ "error": error.to_string(), "userId": token });
            log::error("[WL] Error clearing completed challenge", fields);
            return;
        }
        if let Some(channel) = self.channels.get(Who::Token(token)) {
            channel.update(|state| {
                for key in KEYS {
                    state.streamer_mut().update_setting(key, Value::Null);
                }
            });
        }
    }

    /// Sends the record to overlays and public profiles. Without `allow_offline`, only while the
    /// stream is live.
    pub fn send_record(self: &Arc<Self>, channel: &Arc<Channel>, allow_offline: bool) {
        let view = channel.view();
        if !view.online && !allow_offline {
            return;
        }
        let (app, channel) = (Arc::clone(self), Arc::clone(channel));
        tokio::spawn(async move {
            let record = app.record(&view.streamer, &Options::default()).await;
            let data = (record.lines, record.days, record.days_total);
            if channel.view().online {
                app.overlays.send(&channel.token, "update-wl", &data);
            }
            if !view.streamer.twitch_id.is_empty() {
                app.overlays.send_record(&view.streamer.twitch_id, &data);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    fn period(settings: Value, window: Window) -> (String, Option<u32>, Option<u32>, bool) {
        let rows = settings.as_object().unwrap().clone();
        let streamer = Streamer {
            settings: Settings::new(rows),
            stream_started: time::parse("2026-09-04T08:00:00Z"),
            ..Streamer::default()
        };
        let now = time::parse("2026-09-04T12:00:00Z").unwrap();
        let period = Period::new(&streamer, &window, now);
        let total = period.challenge.map(|challenge| challenge.total);
        (time::iso(period.start), period.covered_days(None, now), total, period.is_over)
    }

    #[test]
    fn picks_the_period_that_the_streamer_chose() {
        let stream = "2026-09-04T08:00:00.000Z";
        for (settings, start, days, total, is_over) in [
            (json!({}), stream, None, None, false),
            (json!({ "wlStatsDays": 1 }), "2026-09-03T12:00:00.000Z", Some(1), None, false),
            (json!({ "wlStatsDays": 30 }), "2026-08-05T12:00:00.000Z", Some(30), None, false),
            (
                json!({ "wlStatsDays": 30, "wlStatsStartDate": "2026-08-21" }),
                "2026-08-21T00:00:00.000Z",
                Some(14),
                Some(30),
                false,
            ),
            (
                json!({ "wlStatsDays": 10, "wlStatsStartDate": "2026-08-21" }),
                stream,
                None,
                None,
                true,
            ),
            (
                json!({ "wlStatsDays": 30, "wlResetAt": "2026-08-28T09:30:00.000Z" }),
                "2026-08-28T09:30:00.000Z",
                Some(30),
                None,
                false,
            ),
            (json!({ "wlResetAt": "2026-09-03T09:30:00.000Z" }), stream, None, None, false),
            (json!({ "wlResetAt": "2027-01-01T00:00:00.000Z" }), stream, None, None, false),
        ] {
            let expected = (start.to_owned(), days, total, is_over);
            assert_eq!(period(settings.clone(), Window::default()), expected, "{settings}");
        }
    }

    #[test]
    fn a_preview_replaces_only_what_it_names() {
        let saved = json!({ "wlStatsDays": 30, "wlStatsStartDate": "2026-08-21" });
        let days = Window { days: Some(Some(20)), start: None };
        assert_eq!(period(saved.clone(), days).2, Some(20));
        let no_start = Window { days: None, start: Some(None) };
        assert_eq!(period(saved, no_start).0, "2026-08-05T12:00:00.000Z");
    }

    #[test]
    fn covers_only_days_since_the_first_match() {
        let at = |text| time::parse(text).unwrap();
        let now = at("2026-09-04T12:00:00Z");
        let period = Period { start: now, days: Some(30), challenge: None, is_over: false };
        let covered = |first| period.covered_days(Some(at(first)), now);
        assert_eq!(covered("2026-08-31T23:00:00Z"), Some(4));
        assert_eq!(covered("2026-09-04T01:00:00Z"), Some(1));
        assert_eq!(covered("2026-01-01T00:00:00Z"), Some(30));
    }

    #[test]
    fn counts_corrections_without_changing_mmr() {
        let group = |lobby: i64, count: i64, won: bool, doubled: bool| {
            json!({
                "_count_won": count, "is_doubledown": doubled, "is_party": false,
                "lobby_type": lobby, "won": won
            })
        };
        let correction = |lobby: i64, delta: i64, won: bool| json!({ "delta": delta, "lobby_type": lobby, "won": won });
        let (ranked, unranked) = count(
            &[group(7, 3, true, false), group(7, 1, false, true), group(0, 2, false, false)],
            &[correction(7, 1, true), correction(0, -1, false), correction(0, -4, true)],
        );
        assert_eq!(ranked, Tally { won: 4, lost: 1, mmr: 25.0 });
        assert_eq!(unranked, Tally { won: 0, lost: 1, mmr: 0.0 });
    }
}
