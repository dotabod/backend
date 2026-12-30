//! `process_clip_request` and `process_stream_request` of `api_server.py`: answers from the
//! database, puts the work on the queue, or does it at once.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};

use super::align;
use super::app::{App, LOG};
use super::db::{NewRequest, Queued};
use super::json::{http_date, truthy};
use super::pipeline::{Options, Source};

/// Stands for the address of the service in results that a worker saved.
pub const HOST: &str = "__HOST_URL__";

pub struct ClipRequest<'a> {
    pub url: &'a str,
    pub id: Option<&'a str>,
    pub debug: bool,
    pub force: bool,
    pub include_image: bool,
    pub queue: bool,
    pub match_id: Option<&'a str>,
    pub only_draft: bool,
    pub in_game: bool,
}

pub struct StreamRequest<'a> {
    pub username: &'a str,
    pub frames: i64,
    pub debug: bool,
    pub include_image: bool,
    pub queue: bool,
}

/// `queue_result_error`: why a result does not hold what its kind of request is for.
pub fn result_error(result: &Value, only_draft: bool) -> Option<String> {
    let Some(result) = result.as_object() else {
        return Some("Missing detection result".to_owned());
    };
    if let Some(error) = result.get("error") {
        return Some(match error.as_str().filter(|error| !error.is_empty()) {
            Some(error) => error.to_owned(),
            None => "Detection failed".to_owned(),
        });
    }
    if only_draft {
        let named = |name: &Value| name.as_str().is_some_and(|name| !name.trim().is_empty());
        let drafted = result.get("is_draft") == Some(&Value::Bool(true))
            && result
                .get("draft_player_order")
                .and_then(Value::as_array)
                .is_some_and(|names| names.iter().any(named));
        return (!drafted).then(|| "No draft names detected".to_owned());
    }
    let players = result.get("players").is_some_and(truthy);
    (!players).then(|| "No heroes detected".to_owned())
}

/// The address of the image of a result, if it has the placeholder.
fn placeholder(result: &Value) -> Option<&str> {
    result["saved_image_path"].as_str().filter(|path| path.contains(HOST))
}

/// Puts the address that the caller used in place of the placeholder.
pub fn with_host(result: &mut Value, host: &str) {
    if let Some(path) = placeholder(result) {
        result["saved_image_path"] = path.replace(HOST, host).into();
    }
}

/// `shutil.copy2`
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if to.exists() && from.canonicalize()? == to.canonicalize()? {
        return Err(io::Error::other("source and destination are the same file"));
    }
    fs::copy(from, to)?;
    let modified = fs::metadata(from)?.modified()?;
    fs::File::options().write(true).open(to)?.set_modified(modified)
}

/// The reply for a request that is on the queue.
fn queued_reply(queued: &Queued, noun: &str) -> Value {
    let row = queued.row.as_ref();
    let status = row.map_or("pending", |row| row.status.as_str());
    let message = if !queued.deduplicated {
        "Your request has been queued for processing".to_owned()
    } else if status == "processing" {
        format!("This {noun} is currently being processed")
    } else {
        format!("This {noun} is already in the processing queue")
    };
    json!({
        "queued": true,
        "request_id": queued.request_id,
        "clip_id": row.and_then(|row| row.clip_id.as_deref()),
        "status": status,
        "position": row.map_or(Some(1), |row| row.position),
        "estimated_wait_seconds": row.map_or(Some(0), |row| row.estimated_wait_seconds),
        "estimated_completion_time":
            row.and_then(|row| row.estimated_completion_time).map(http_date),
        "message": message,
    })
}

impl App {
    /// `get_image_url`: copies a frame to where `/images/` serves it from.
    fn publish(&self, result: &mut Value, name: &str, host: &str) {
        let Some(frame) = result["best_frame_info"]["frame_path"].as_str().map(str::to_owned)
        else {
            return;
        };
        let file = format!("{name}.jpg");
        // The name is from the request. A path in it would write outside the folder.
        if file.contains(['/', '\\']) {
            LOG.error(format!("Error copying frame image: {file} is not a file name"));
            return;
        }
        match copy(Path::new(&frame), &self.workshop.frames().join(&file)) {
            Ok(()) => {
                let url = format!("{host}/images/{file}");
                result["frame_image_url"] = url.as_str().into();
                result["saved_image_path"] = url.into();
                result["best_frame_path"] = frame.into();
            }
            Err(error) => LOG.error(format!("Error copying frame image: {error}")),
        }
    }

    /// The result that is already there for a clip request, if one answers it. `host` is the
    /// address of the request, and `None` for a worker.
    async fn cached(
        &self,
        request: &ClipRequest<'_>,
        host: Option<&str>,
    ) -> Result<Option<Value>, String> {
        let match_id = request.match_id.filter(|id| !id.is_empty());
        if let Some(match_id) = match_id {
            if request.only_draft {
                let draft = self.db.latest_draft(match_id).await;
                if let Some(mut draft) =
                    draft.filter(|draft| truthy(draft) && result_error(draft, true).is_none())
                {
                    if let Some(host) = host {
                        with_host(&mut draft, host);
                    }
                    draft["match_id"] = match_id.into();
                    return Ok(Some(draft));
                }
            } else if !request.in_game {
                // An in-game clip is always read, to add to what the match already has.
                let status = self.db.match_status(match_id).await;
                if let Some(status) = status.filter(|status| status.status == "completed") {
                    let clip_id = status.clip_id.unwrap_or_default();
                    LOG.info(format!(
                        "Match ID {match_id} already has a completed result for clip {clip_id}, \
                         using that instead"
                    ));
                    if let Some(mut result) = self.db.clip_result(&clip_id).await.filter(truthy) {
                        if let Some(host) = host {
                            with_host(&mut result, host);
                        }
                        result["match_id"] = match_id.into();
                        result["clip_id"] = clip_id.into();
                        return Ok(Some(result));
                    }
                }
            }
        }

        let Some(clip_id) = request.id.filter(|id| !id.is_empty()) else { return Ok(None) };
        let Some(mut result) = self.db.clip_result(clip_id).await.filter(truthy) else {
            return Ok(None);
        };
        LOG.info(format!("Returning cached result for clip ID: {clip_id}"));
        if let Some(host) = host.filter(|_| request.include_image) {
            let frame = result["best_frame_path"].as_str().map(str::to_owned);
            let missing = result.get("frame_image_url").is_none();
            if let Some(frame) = frame.filter(|path| missing && Path::new(path).exists()) {
                let mut copied = json!({ "best_frame_info": { "frame_path": frame } });
                self.publish(&mut copied, clip_id, host);
                if let Some(path) = copied.get("saved_image_path") {
                    result["saved_image_path"] = path.clone();
                    self.db.save_clip_result(clip_id, request.url, &result, None, match_id).await;
                }
            }
        }
        if placeholder(&result).is_some() {
            // Python has no address in a worker, and fails the request.
            let host = host.ok_or("Working outside of request context.")?;
            with_host(&mut result, host);
        }
        if request.only_draft {
            return Ok(result_error(&result, true).is_none().then_some(result));
        }
        let list = |key: &str| result.get(key).cloned().unwrap_or_else(|| json!([]));
        Ok(Some(json!({
            "saved_image_path": result.get("saved_image_path"),
            "players": list("players"),
            "heroes": list("heroes"),
        })))
    }

    /// An error means that the clip is not there yet.
    pub async fn clip_request(
        self: &Arc<Self>,
        request: &ClipRequest<'_>,
        host: Option<&str>,
    ) -> Result<Value, String> {
        if !request.force {
            if let Some(result) = self.cached(request, host).await? {
                return Ok(result);
            }
        }
        let match_id = request.match_id.filter(|id| !id.is_empty());
        if request.queue && !self.config.run_locally {
            let queued = self
                .db
                .add_to_queue(&NewRequest {
                    request_type: if request.in_game { "clip_in_game" } else { "clip" },
                    clip_id: request.id,
                    clip_url: Some(request.url),
                    stream_username: None,
                    num_frames: 3,
                    debug: request.debug,
                    force: request.force,
                    include_image: request.include_image,
                    match_id: request.match_id,
                    only_draft: request.only_draft,
                })
                .await;
            if !queued.deduplicated {
                self.start_workers();
            }
            return Ok(queued_reply(&queued, "clip"));
        }
        if !self.config.run_locally {
            LOG.warning(format!(
                "Queue bypassed; processing clip synchronously (clip_id={}, match_id={}, \
                 only_draft={})",
                request.id.unwrap_or("None"),
                request.match_id.unwrap_or("None"),
                request.only_draft
            ));
        }

        LOG.info(format!(
            "Processing clip URL: {} (debug={}, force={}, include_image={})",
            request.url, request.debug, request.force, request.include_image
        ));
        let started = Instant::now();
        let options = Options {
            debug: request.debug,
            only_draft: request.only_draft,
            in_game: request.in_game,
        };
        let pipeline = self.pipeline().await?;
        let result = pipeline.process(Source::Clip(request.url), options).await?;
        let seconds = started.elapsed().as_secs_f64();
        LOG.info(format!("Clip processed in {seconds:.2} seconds"));
        let Some(mut result) = result else {
            return Ok(json!({ "error": "Failed to process clip or no heroes detected" }));
        };
        result["processing_time"] = format!("{seconds:.2}s").into();

        let id = request.id.filter(|id| !id.is_empty());
        let image_host = host.filter(|_| request.include_image);
        if let Some(host) = image_host {
            self.publish(&mut result, id.unwrap_or("None"), host);
        }

        if let Some(match_id) = match_id.filter(|_| !result.get("is_draft").is_some_and(truthy)) {
            let draft = self.db.latest_draft(match_id).await;
            if let Some(draft) = draft.filter(|draft| truthy(&draft["draft_player_order"])) {
                align::apply(&mut result, &draft);
            }
        }

        if let Some(id) = id {
            let mut saved = result.clone();
            if let Some(map) = saved.as_object_mut().filter(|_| host.is_none()) {
                map.shift_remove("frame_image_url");
            }
            let cached = self
                .db
                .save_clip_result(id, request.url, &saved, Some(seconds), request.match_id)
                .await;
            if cached {
                LOG.info(format!("Cached result for clip ID: {id}"));
            } else {
                LOG.warning(format!("Failed to cache result for clip ID: {id}"));
                if let Some(host) = image_host.filter(|_| result.get("frame_image_url").is_none()) {
                    self.publish(&mut result, id, host);
                }
            }
        }
        Ok(result)
    }

    pub async fn stream_request(
        self: &Arc<Self>,
        request: &StreamRequest<'_>,
        host: Option<&str>,
    ) -> Result<Value, String> {
        if request.queue && !self.config.run_locally {
            let queued = self
                .db
                .add_to_queue(&NewRequest {
                    request_type: "stream",
                    clip_id: None,
                    clip_url: None,
                    stream_username: Some(request.username),
                    num_frames: i32::try_from(request.frames).unwrap_or(i32::MAX),
                    debug: request.debug,
                    force: false,
                    include_image: request.include_image,
                    match_id: None,
                    only_draft: false,
                })
                .await;
            if !queued.deduplicated {
                self.start_workers();
            }
            return Ok(queued_reply(&queued, "stream"));
        }
        LOG.info(format!(
            "Processing stream for username: {} (frames={}, debug={}, include_image={})",
            request.username, request.frames, request.debug, request.include_image
        ));
        let started = Instant::now();
        let source = Source::Stream { username: request.username, frames: request.frames };
        let options = Options { debug: request.debug, ..Options::default() };
        let pipeline = self.pipeline().await?;
        let result = pipeline.process(source, options).await?;
        let seconds = started.elapsed().as_secs_f64();
        LOG.info(format!("Stream processed in {seconds:.2} seconds"));
        let Some(mut result) = result else {
            return Ok(json!({ "error": "Failed to process stream or no heroes detected" }));
        };
        result["processing_time"] = format!("{seconds:.2}s").into();
        if let Some(host) = host.filter(|_| request.include_image) {
            self.publish(&mut result, &format!("stream_{}", request.username), host);
        }
        Ok(result)
    }
}
