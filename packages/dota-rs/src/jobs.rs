//! What the service does on a timer. Port of the intervals in `gsi-server.ts` and of
//! `remind-unresolved-matches.ts`.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dotabod_common::log;
use jiff::Timestamp;
use redis::RedisResult;
use serde_json::json;
use tokio::time::{interval_at, MissedTickBehavior};

use crate::app::App;
use crate::channel::View;
use crate::locales::{self, Locales};
use crate::patches::{self, PatchChecker};
use crate::record::session_start;
use crate::service::Service;
use crate::streamer::Gate;
use crate::telemetry::{self, Handlers, Registries};
use crate::unresolved;
use crate::verification::Verifier;

const SAMPLE_EVERY: Duration = Duration::from_secs(1);
const EXPIRE_EVERY: Duration = Duration::from_secs(15);
const REMIND_EVERY: Duration = Duration::from_secs(5 * 60);
const VERIFY_EVERY: Duration = Duration::from_secs(2 * 60);

/// Starts everything. `started` is when the process began.
pub fn start(app: &Arc<App>, service: &Arc<Service>, locales: Option<Locales>, started: Instant) {
    repeat(SAMPLE_EVERY, app, |app| async move { app.health.sample(Instant::now()) });
    repeat(EXPIRE_EVERY, app, |app| async move { app.expire_packets() });
    repeat(REMIND_EVERY, app, |app| async move { remind(&app).await });
    repeat(telemetry::LOG_EVERY, app, move |app| async move {
        log::info(telemetry::MESSAGE, telemetry(&app, started));
    });

    let (checks, service) = (Arc::clone(app), Arc::clone(service));
    tokio::spawn(async move {
        let mut verifier = Verifier::default();
        let mut ticks = ticks(VERIFY_EVERY);
        loop {
            ticks.tick().await;
            verifier.run(&checks.database, &checks.steam, &*service).await;
        }
    });

    let patches = Arc::clone(app);
    tokio::spawn(async move {
        let url = patches.config.patch_url.clone();
        let mut checker = PatchChecker::new(patches.http.clone(), url);
        // Learns the current version, so that a restart announces nothing.
        checker.check().await;
        let mut ticks = ticks(patches::CHECK_EVERY);
        loop {
            ticks.tick().await;
            if let Some(version) = checker.check().await {
                announce_patch(&patches, &version);
            }
        }
    });

    if let Some(mut locales) = locales {
        let app = Arc::clone(app);
        tokio::spawn(async move {
            let mut ticks = ticks(locales::CHECK_EVERY);
            loop {
                ticks.tick().await;
                if locales.update() {
                    app.set_translations(locales.translations());
                    log::info("Translation reloaded", json!({}));
                }
            }
        });
    }
}

/// The first tick comes after `every`. A slow run delays the next one, so two never overlap.
fn ticks(every: Duration) -> tokio::time::Interval {
    let mut ticks = interval_at(tokio::time::Instant::now() + every, every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticks
}

fn repeat<F, W>(every: Duration, app: &Arc<App>, work: F)
where
    F: Fn(Arc<App>) -> W + Send + 'static,
    W: Future<Output = ()> + Send,
{
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let mut ticks = ticks(every);
        loop {
            ticks.tick().await;
            work(Arc::clone(&app)).await;
        }
    });
}

pub fn announce_patch(app: &Arc<App>, version: &str) {
    for channel in app.channels.all() {
        let view = channel.view();
        if view.online && !view.disabled {
            let options = json!({ "emote": "PogChamp", "version": version });
            let text = app.t(&view.streamer, "dotapatch.newPatch", options);
            app.say(&view.streamer, Gate::Chatter("dotapatch"), text);
        }
    }
}

/// Reminds the moderators of live streams once about each match without a result.
pub async fn remind(app: &App) {
    for channel in app.channels.all() {
        let view = channel.view();
        // Otherwise a match would count as announced although nothing was said.
        if !view.online || !view.streamer.may_say(Gate::Setting("tellChatBets")) {
            continue;
        }
        if let Err(error) = remind_one(app, &view).await {
            let fields = json!({ "e": error.to_string(), "name": view.streamer.name });
            log::error("[BETS] Error reminding unresolved matches", fields);
        }
    }
}

async fn remind_one(app: &App, view: &View) -> RedisResult<()> {
    let (streamer, now) = (&view.streamer, Timestamp::now());
    let current = view.match_id().unwrap_or_default();
    let since = session_start(streamer);
    let matches = unresolved::load(&app.database, &streamer.token, current, since).await;
    let matches = matches.unwrap_or_default();
    let due = unresolved::due(&app.store, &streamer.token, matches, now).await?;
    if due.is_empty() {
        return Ok(());
    }
    let list: Vec<_> = due.iter().map(|unresolved| unresolved.describe(now)).collect();
    let options =
        json!({ "count": due.len(), "emote": "PauseChamp", "matchList": list.join(", ") });
    let text = app.t(streamer, "bets.unresolvedReminder", options);
    // Without the stream delay, because a restart would lose a waiting message.
    app.say_now(streamer, Gate::Setting("tellChatBets"), &text);
    for unresolved in &due {
        unresolved::mark_reminded(&app.store, &streamer.token, &unresolved.match_id).await?;
    }
    Ok(())
}

fn telemetry(app: &App, started: Instant) -> serde_json::Value {
    let now = Instant::now();
    let mut handlers = Handlers::default();
    for channel in app.channels.all() {
        channel.update(|state| {
            let session = &state.session;
            handlers.add(
                session.is_online(),
                session.received_at(),
                session.pending_since(),
                state.seen_events(),
                &app.health,
                now,
            );
        });
    }
    let registries = Registries {
        looking_up: app.lookups_running(),
        draft_starts: app.draft_starts.len(),
        game_clips: app.game_clips.len(),
    };
    telemetry::report(&handlers, &registries, app.health.total_posts(), now - started)
}
