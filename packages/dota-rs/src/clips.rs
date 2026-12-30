//! Creates clips of the draft and the match for Vision. Port of `clip-schedule.ts` and
//! `create-ready-clip.ts`.
//!
//! Scheduled clips are also kept in Redis, because a restart would otherwise lose the only look
//! at the players' names. Node can read what this writes and the other way around.

use std::sync::Arc;
use std::time::Duration;

use dotabod_common::{log, twitch};
use jiff::Timestamp;
use serde_json::{json, Value};
use tokio::time::{sleep, Instant};

use crate::app::{unique_id, App};
use crate::channel::View;

const KEY: &str = "dota:clip-schedule";
/// Later than this the clip would show something else.
const TOO_LATE_MS: i64 = 90_000;
const POLL_EVERY: Duration = Duration::from_secs(5);
const VISION_TIMEOUT: Duration = Duration::from_secs(30);

/// What a clip shows. Each one is read by another part of Vision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Screen {
    /// Only names.
    Draft,
    /// Names, ranks and heroes, for the 30 seconds before the match.
    Strategy,
    /// Only heroes, during the whole match.
    Game,
}

struct Plan {
    path: &'static str,
    label: &'static str,
    state: &'static str,
    /// From the start of the game state to the end of the clip.
    delay: Duration,
    /// In seconds. Twitch takes 30 without one, and 60 at most.
    duration: Option<u32>,
    /// Twitch reports a clip as ready some seconds before it can be downloaded.
    first_wait: Duration,
    attempts: u32,
    polls: u32,
    give_up_after: Option<Duration>,
}

const DRAFT: Plan = Plan {
    path: "detect_draft",
    label: "[Draft Clip]",
    state: "DOTA_GAMERULES_STATE_PLAYER_DRAFT",
    delay: Duration::from_secs(46),
    duration: None,
    first_wait: Duration::ZERO,
    attempts: 2,
    // A new clip starts processing from scratch, so wait for the first one long enough.
    polls: 5,
    // The draft is only visible for a short time.
    give_up_after: Some(Duration::from_secs(45)),
};

const STRATEGY: Plan = Plan {
    path: "detect",
    label: "[Clip]",
    state: "DOTA_GAMERULES_STATE_STRATEGY_TIME",
    // Measured: the clip then starts about 15 seconds before the panel disappears. To adjust it,
    // read the countdown in the first frame of several clips with `scripts/clip-debug`.
    delay: Duration::from_millis(43_750),
    duration: Some(60),
    first_wait: Duration::from_secs(20),
    attempts: 3,
    polls: 4,
    give_up_after: None,
};

const GAME: Plan = Plan {
    path: "detect_in_game",
    label: "[In-Game Clip]",
    state: "DOTA_GAMERULES_STATE_GAME_IN_PROGRESS",
    delay: Duration::from_secs(60),
    ..STRATEGY
};

impl Screen {
    const ALL: [Self; 3] = [Self::Draft, Self::Strategy, Self::Game];

    pub fn of_state(state: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|screen| screen.plan().state == state)
    }

    fn plan(self) -> &'static Plan {
        match self {
            Self::Draft => &DRAFT,
            Self::Strategy => &STRATEGY,
            Self::Game => &GAME,
        }
    }
}

/// A scheduled clip as stored in Redis.
struct Task {
    screen: Screen,
    twitch_id: String,
    match_id: Option<String>,
    execute_at: i64,
    /// For the log.
    context: Value,
}

impl Task {
    fn read(member: &str) -> Option<Self> {
        let member: Value = serde_json::from_str(member).ok()?;
        let path = member["detectPath"].as_str()?;
        Some(Self {
            screen: Screen::ALL.into_iter().find(|screen| screen.plan().path == path)?,
            twitch_id: member["accountId"].as_str()?.to_owned(),
            match_id: member["matchId"].as_str().map(str::to_owned),
            execute_at: member["executeAt"].as_f64()? as i64,
            context: member["logContext"].clone(),
        })
    }

    fn fields(&self, more: Value) -> Value {
        let mut fields = self.context.as_object().cloned().unwrap_or_default();
        fields.extend(more.as_object().cloned().unwrap_or_default());
        fields.into()
    }
}

impl App {
    /// Creates a clip once viewers see the screen.
    pub(crate) async fn schedule_clip(self: &Arc<Self>, view: &View, screen: Screen) {
        let plan = screen.plan();
        // Without the general delay, which is only there for chat.
        let delay = plan.delay + view.streamer.chat_delay(true);
        let millis = |time: Duration| u64::try_from(time.as_millis()).unwrap_or_default();
        let execute_at =
            Timestamp::now().as_millisecond() + i64::try_from(millis(delay)).unwrap_or_default();
        let mut opts = json!({
            "initialDelayMs": millis(plan.first_wait), "maxAttempts": plan.attempts,
            "pollAttempts": plan.polls, "pollIntervalMs": millis(POLL_EVERY)
        });
        if let Some(seconds) = plan.duration {
            opts["durationSeconds"] = seconds.into();
        }
        if let Some(limit) = plan.give_up_after {
            opts["deadlineMs"] = millis(limit).into();
        }
        let mut context = json!({ "name": view.streamer.name, "state": plan.state });
        let mut member = json!({
            "accountId": view.streamer.twitch_id, "detectPath": plan.path,
            "executeAt": execute_at, "id": unique_id(), "logPrefix": plan.label, "opts": opts
        });
        if let Some(match_id) = view.match_id() {
            context["matchId"] = match_id.into();
            member["matchId"] = match_id.into();
        }
        member["logContext"] = context;
        let member = member.to_string();
        if let Err(error) = self.store.add_timed(KEY, &member, execute_at).await {
            let fields = json!({ "error": error.to_string() });
            log::error("[ClipSchedule] Failed to persist scheduled clip", fields);
        }
        self.queue_clip(delay, member);
    }

    fn queue_clip(self: &Arc<Self>, delay: Duration, member: String) {
        let app = Arc::clone(self);
        self.queue.add(delay, async move { app.fire_clip(&member).await });
    }

    /// Schedules the clips again that a restart interrupted. Call once at the start.
    pub async fn restore_clips(self: &Arc<Self>) {
        let members = match self.store.timed(KEY).await {
            Ok(members) => members,
            Err(error) => {
                let message = "[ClipSchedule] Failed to read persisted clips on startup";
                log::error(message, json!({ "error": error.to_string() }));
                return;
            }
        };
        let now = Timestamp::now().as_millisecond();
        let (mut restored, mut dropped) = (0, 0);
        for member in members {
            let due = Task::read(&member).map(|task| task.execute_at);
            if let Some(due) = due.filter(|due| now - due <= TOO_LATE_MS) {
                restored += 1;
                let delay = u64::try_from(due - now).unwrap_or_default();
                self.queue_clip(Duration::from_millis(delay), member);
                continue;
            }
            dropped += 1;
            if let Err(error) = self.store.remove_timed(KEY, &member).await {
                let fields = json!({ "error": error.to_string() });
                log::error("[ClipSchedule] Failed to remove persisted clip", fields);
            }
        }
        if restored + dropped > 0 {
            let fields = json!({ "dropped": dropped, "rearmed": restored });
            log::info("[ClipSchedule] Re-armed persisted clip tasks after startup", fields);
        }
    }

    async fn fire_clip(&self, member: &str) {
        let Some(task) = Task::read(member) else {
            log::error("[ClipSchedule] Could not parse scheduled clip member", json!({}));
            return;
        };
        match self.store.remove_timed(KEY, member).await {
            Ok(true) => {}
            // Already created before a restart.
            Ok(false) => return,
            Err(error) => {
                let fields = task.fields(json!({ "error": error.to_string() }));
                log::error("[ClipSchedule] zRem failed; running clip task anyway", fields);
            }
        }
        let label = task.screen.plan().label;
        let Some(clip_id) = self.ready_clip(&task).await else {
            // Twitch often fails to process a clip.
            let message = "no usable clip after retries; skipping vision submission";
            log::warn(&format!("{label} {message}"), task.fields(json!({})));
            return;
        };
        let Some(vision) = &self.config.vision else {
            let message = format!("{label} No VISION_API_HOST set");
            log::error(&message, task.fields(json!({})));
            return;
        };
        let match_id = task.match_id.as_deref().unwrap_or("undefined");
        let request = self
            .http
            .get(format!("{}/{}", vision.url, task.screen.plan().path))
            .query(&[("clip_id", clip_id.as_str()), ("match_id", match_id)])
            .header("X-API-Key", &vision.key)
            .timeout(VISION_TIMEOUT);
        if let Err(error) = request.send().await {
            let error = error.without_url().to_string();
            let fields = task.fields(json!({ "clipId": clip_id, "error": error }));
            log::error(&format!("{label} Error sending clip processing request"), fields);
        }
    }

    /// Creates a clip and waits until Twitch has processed it.
    async fn ready_clip(&self, task: &Task) -> Option<String> {
        let plan = task.screen.plan();
        let label = plan.label;
        let started = Instant::now();
        let is_too_late =
            |wait| plan.give_up_after.is_some_and(|limit| started.elapsed() + wait > limit);
        for attempt in 1..=plan.attempts {
            if is_too_late(Duration::ZERO) {
                return None;
            }
            let id = match self.twitch.create_clip(&task.twitch_id, plan.duration).await {
                Ok(id) => id,
                Err(twitch::Error::StreamNotLive) => {
                    let fields = task.fields(json!({ "attempt": attempt }));
                    let message = "createClip skipped — channel offline";
                    log::info(&format!("{label} {message}"), fields);
                    return None;
                }
                Err(twitch::Error::MissingScope(_)) => {
                    let fields = task.fields(json!({ "attempt": attempt }));
                    let message = "createClip skipped — token missing clips:edit scope";
                    log::warn(&format!("{label} {message}"), fields);
                    return None;
                }
                Err(error) => {
                    let fields =
                        task.fields(json!({ "attempt": attempt, "error": error.to_string() }));
                    log::error(&format!("{label} createClip failed"), fields);
                    let is_limited = error.status() == Some(429);
                    let wait = if is_limited { POLL_EVERY * attempt } else { POLL_EVERY };
                    if attempt == plan.attempts || is_too_late(wait) {
                        return None;
                    }
                    sleep(wait).await;
                    continue;
                }
            };
            let fields = task.fields(json!({ "attempt": attempt, "clipId": id }));
            log::info(&format!("{label} clip created"), fields.clone());
            sleep(plan.first_wait).await;
            for poll in 1..=plan.polls {
                if is_too_late(Duration::ZERO) {
                    return None;
                }
                match self.twitch.clip(&id).await {
                    Ok(Some(clip)) if clip.duration > 0.0 => {
                        log::info(&format!("{label} clip ready"), fields);
                        return Some(id);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let mut fields = fields.clone();
                        fields["error"] = error.to_string().into();
                        fields["poll"] = poll.into();
                        log::warn(&format!("{label} Error checking clip readiness"), fields);
                    }
                }
                if poll < plan.polls {
                    sleep(POLL_EVERY).await;
                }
            }
            log::warn(&format!("{label} clip did not transcode; recreating"), fields);
        }
        None
    }
}
