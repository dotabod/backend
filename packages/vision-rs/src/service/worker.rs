//! A queue worker, `process_queue_worker` of `api_server.py`.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};

use super::app::{App, LOG};
use super::db::QueueRow;
use super::requests::{result_error, ClipRequest, StreamRequest, HOST};
use super::twitch;

/// An empty queue is looked at less and less often.
const IDLE_STEP: u64 = 5;
const LONGEST_IDLE: u64 = 60;
const BETWEEN_REQUESTS: Duration = Duration::from_secs(1);
const RETRY_AFTER_SECONDS: f64 = 60.0;

/// What became of a request before it needed any work.
enum Outcome {
    Answered(String),
    Read(Result<Value, String>),
}

fn is_clip(request: &QueueRow) -> bool {
    matches!(request.request_type.as_str(), "clip" | "clip_in_game")
}

/// Points the result at the image, if the frame it names is there.
fn set_image(result: &mut Value, file: &str) {
    let found = result["best_frame_info"]["frame_path"]
        .as_str()
        .is_some_and(|path| Path::new(path).exists());
    if found {
        result["saved_image_path"] = format!("{HOST}/images/{file}.jpg").into();
    }
}

async fn work(app: &Arc<App>, name: &str, request: &QueueRow) -> Outcome {
    let match_id = request.match_id.as_deref().filter(|id| !id.is_empty());
    match request.request_type.as_str() {
        "clip" | "clip_in_game" => {
            let in_game = request.request_type == "clip_in_game";
            if let Some(match_id) = match_id.filter(|_| !request.force) {
                if request.only_draft {
                    let draft = app.db.latest_draft(match_id).await;
                    if let Some(draft) = draft.filter(|draft| result_error(draft, true).is_none()) {
                        let clip = draft["clip_id"].as_str().filter(|id| !id.is_empty());
                        let clip = clip.unwrap_or("unknown").to_owned();
                        LOG.info(format!(
                            "[{name}] Match ID {match_id} already has a draft result (clip {clip})"
                        ));
                        return Outcome::Answered(clip);
                    }
                } else if !in_game {
                    let status = app.db.match_status(match_id).await;
                    if let Some(status) = status.filter(|status| status.status == "completed") {
                        let clip = status.clip_id.unwrap_or_default();
                        LOG.info(format!(
                            "[{name}] Match ID {match_id} already completed for clip {clip}"
                        ));
                        if app.db.clip_result(&clip).await.is_some() {
                            return Outcome::Answered(clip);
                        }
                    }
                }
            }
            let url = request.clip_url.as_deref().unwrap_or_default();
            LOG.info(format!("[{name}] Processing clip request: {url}"));
            let clip = ClipRequest {
                url,
                id: request.clip_id.as_deref(),
                debug: request.debug,
                force: request.force,
                include_image: request.include_image,
                queue: false,
                match_id: request.match_id.as_deref(),
                only_draft: request.only_draft,
                in_game,
            };
            let mut result = app.clip_request(&clip, None).await;
            if let (Ok(result), Some(id)) = (&mut result, clip.id.filter(|id| !id.is_empty())) {
                set_image(result, id);
            }
            Outcome::Read(result)
        }
        "stream" => {
            let username = request.stream_username.as_deref().unwrap_or_default();
            LOG.info(format!("[{name}] Processing stream request: {username}"));
            let stream = StreamRequest {
                username,
                frames: request.num_frames.map_or(3, i64::from),
                debug: request.debug,
                include_image: request.include_image,
                queue: false,
            };
            let mut result = app.stream_request(&stream, None).await;
            if let Ok(result) = &mut result {
                set_image(result, &format!("stream_{username}"));
            }
            Outcome::Read(result)
        }
        other => Outcome::Read(Err(format!("Unknown request type: {other}"))),
    }
}

/// Files what a request came to.
async fn finish(
    app: &App,
    name: &str,
    request: &QueueRow,
    result: Result<Value, String>,
    seconds: f64,
) {
    let _guard = app.queue_lock.lock().await;
    let id = request.request_id.as_str();
    let mut result = match result {
        Ok(result) => result,
        Err(error) => {
            // Twitch reports a new clip as ready before all its servers have it.
            let transient = is_clip(request)
                && (error.contains(twitch::NOT_FOUND) || error.contains(twitch::NOT_RENDERED));
            if transient && app.db.requeue_for_retry(id, RETRY_AFTER_SECONDS).await {
                LOG.warning(format!("[{name}] Re-queued request {id} (transient): {error}"));
            } else {
                let reason = if transient { "transient" } else { "permanent" };
                app.db.update_status(id, "failed", None, Some(reason)).await;
                LOG.error(format!("[{name}] Failed request {id} ({reason}): {error}"));
            }
            return;
        }
    };
    if let Some(error) = result_error(&result, request.only_draft) {
        app.db.update_status(id, "failed", None, Some("permanent")).await;
        LOG.error(format!("[{name}] Failed request {id}: {error}"));
        return;
    }
    result["processing_time"] = format!("{seconds:.2}s").into();
    let clip_id = request.clip_id.as_deref().filter(|clip| !clip.is_empty());
    if let Some(clip_id) = clip_id.filter(|_| is_clip(request)) {
        result.as_object_mut().map(|map: &mut Map<_, _>| map.shift_remove("frame_image_url"));
        let url = request.clip_url.as_deref().unwrap_or_default();
        let match_id = request.match_id.as_deref();
        app.db.save_clip_result(clip_id, url, &result, Some(seconds), match_id).await;
    }
    app.db.update_status(id, "completed", request.clip_id.as_deref(), None).await;
    LOG.info(format!("[{name}] Completed request {id}"));
}

/// Waits before the next look at an empty queue, and returns how many looks in a row found it empty.
/// Retries become due without a wake-up, so the wait also ends by itself.
async fn rest(wakeups: &Semaphore, empty_checks: u64) -> u64 {
    let empty_checks = empty_checks + 1;
    let longest = Duration::from_secs((IDLE_STEP * empty_checks).min(LONGEST_IDLE));
    match timeout(longest, wakeups.acquire()).await {
        // A busy worker may have taken the entry already. What is left of its wake-up must not
        // make the waits longer.
        Ok(Ok(permit)) => {
            permit.forget();
            0
        }
        _ => empty_checks,
    }
}

pub async fn run(app: Arc<App>, name: String) {
    LOG.info(format!("[{name}] Queue worker thread started"));
    let mut empty_checks = 0;
    loop {
        let request = {
            let _guard = app.queue_lock.lock().await;
            let request = app.db.next_pending().await;
            if let Some(request) = &request {
                app.db.update_status(&request.request_id, "processing", None, None).await;
                LOG.info(format!("[{name}] Picked up request {} from queue", request.request_id));
            }
            request
        };
        let Some(request) = request else {
            empty_checks = rest(&app.wakeups, empty_checks).await;
            continue;
        };
        empty_checks = 0;

        let id = &request.request_id;
        LOG.info(format!("[{name}] Processing request {id}"));
        let started = Instant::now();
        match work(&app, &name, &request).await {
            Outcome::Answered(clip_id) => {
                app.db.update_status(id, "completed", Some(&clip_id), None).await;
                continue;
            }
            Outcome::Read(result) => {
                if let Err(error) = &result {
                    LOG.error(format!("[{name}] Error processing request {id}: {error}"));
                }
                let seconds = started.elapsed().as_secs_f64();
                LOG.info(format!("[{name}] Request {id} processed in {seconds:.2}s"));
                finish(&app, &name, &request, result, seconds).await;
            }
        }
        sleep(BETWEEN_REQUESTS).await;
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::Instant;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn waits_longer_while_the_queue_stays_empty() {
        let wakeups = Semaphore::new(0);
        let (mut empty_checks, mut waits) = (0, Vec::new());
        for _ in 0..13 {
            let started = Instant::now();
            empty_checks = rest(&wakeups, empty_checks).await;
            waits.push(started.elapsed().as_secs());
        }
        assert_eq!(waits, [5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 60]);
    }

    #[tokio::test(start_paused = true)]
    async fn each_new_request_wakes_one_idle_worker() {
        let wakeups = Semaphore::new(0);
        let started = Instant::now();
        let request = async {
            sleep(Duration::from_secs(1)).await;
            wakeups.add_permits(2);
        };
        let workers = async { tokio::join!(rest(&wakeups, 3), rest(&wakeups, 3)) };
        assert_eq!(tokio::join!(request, workers).1, (0, 0));
        assert_eq!(started.elapsed().as_secs(), 1);
        assert_eq!(wakeups.available_permits(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_came_before_the_wait_is_not_missed() {
        let wakeups = Semaphore::new(1);
        let started = Instant::now();
        assert_eq!(rest(&wakeups, 5).await, 0);
        assert_eq!(started.elapsed().as_secs(), 0);
        assert_eq!(rest(&wakeups, 0).await, 1);
        assert_eq!(started.elapsed().as_secs(), 5);
    }
}
