//! From a clip or a stream to the roster, as `process_media` of `dota_hero_detection.py` does.

use std::sync::Arc;
use std::time::Instant;

use reqwest::Client;
use serde_json::{json, Value};

use super::frames::Workshop;
use super::log::Logger;
use super::picture;
use super::stream::{self, Twitch};
use super::twitch::{self, Clip};
use crate::{is_low_confidence, is_valid_hud, players, BestFrame, Hero, Recognizer, Team};

const LOG: Logger = Logger("dota_hero_detection");
const LOOKUP_ATTEMPTS: u32 = 10;

pub enum Source<'a> {
    Clip(&'a str),
    Stream { username: &'a str, frames: i64 },
}

#[derive(Clone, Copy, Default)]
pub struct Options {
    pub debug: bool,
    pub only_draft: bool,
    pub in_game: bool,
}

pub struct Pipeline<'a> {
    pub twitch: Twitch<'a>,
    pub client: &'a Client,
    pub workshop: &'a Workshop,
    pub recognizer: Arc<Recognizer>,
}

fn sort(heroes: &mut [Hero]) {
    heroes.sort_by_key(|hero| (hero.team == Team::Dire, hero.position));
}

fn mark_weak(heroes: &mut [Hero], threshold: f64) {
    for hero in heroes {
        if is_low_confidence(hero, threshold) {
            hero.low_confidence = true;
        }
    }
}

impl Pipeline<'_> {
    /// `Ok(None)` when nothing could be read. An error means that the clip is not there yet
    /// and another try later may work.
    pub async fn process(
        &self,
        source: Source<'_>,
        options: Options,
    ) -> Result<Option<Value>, String> {
        match self.read(source, options).await {
            Ok(result) => Ok(result),
            Err(error) => {
                LOG.error(format!("Error processing media: {error}"));
                if error.contains(twitch::NOT_FOUND) || error.contains(twitch::NOT_RENDERED) {
                    Err(error)
                } else {
                    Ok(None)
                }
            }
        }
    }

    async fn read(&self, source: Source<'_>, options: Options) -> Result<Option<Value>, String> {
        let mut clip = None;
        let (source_type, name, paths) = match source {
            Source::Clip(url) => {
                LOG.info(format!("Processing clip: {url}"));
                let found =
                    twitch::lookup(self.client, self.twitch.gql_url, url, LOOKUP_ATTEMPTS).await?;
                let first = self.workshop.first_frame(self.client, &found).await?;
                clip = Some(found);
                ("clip", url, vec![first])
            }
            Source::Stream { username, frames } => {
                LOG.info(format!("Processing stream for user: {username}"));
                let paths = stream::capture(
                    &self.twitch,
                    self.workshop,
                    Arc::clone(&self.recognizer),
                    username,
                    frames,
                )
                .await;
                if paths.is_empty() {
                    LOG.error(format!("Failed to capture frames from stream: {username}"));
                    return Ok(None);
                }
                ("stream", username, paths)
            }
        };
        let origin = Origin { source_type, name };
        if options.only_draft || options.in_game {
            return self.single_frame(paths[0].clone(), origin, options).await;
        }
        self.strategy(clip, paths, origin, options.debug).await
    }

    /// Drafts and the in-game bar are read from the first frame alone.
    async fn single_frame(
        &self,
        path: String,
        origin: Origin<'_>,
        options: Options,
    ) -> Result<Option<Value>, String> {
        let recognizer = Arc::clone(&self.recognizer);
        let Origin { source_type, name } = origin;
        if options.only_draft {
            let debug = options.debug;
            let draft = self
                .workshop
                .run(move || {
                    let frame = picture::read(path.as_ref())?;
                    Some(recognizer.draft(&frame, debug))
                })
                .await?;
            let Some(draft) = draft else { return Ok(None) };
            let mut result = match draft {
                Some(draft) => serde_json::to_value(draft).map_err(|error| error.to_string())?,
                None => json!({ "is_draft": false }),
            };
            result["source_type"] = source_type.into();
            result["source"] = name.into();
            return Ok(Some(result));
        }
        let heroes = self
            .workshop
            .run(move || Some(recognizer.in_game(&picture::read(path.as_ref())?)))
            .await?;
        let Some(mut heroes) = heroes else { return Ok(None) };
        let settings = self.recognizer.settings();
        let threshold = settings.in_game_confidence_threshold;
        sort(&mut heroes);
        mark_weak(&mut heroes, threshold);
        if !is_valid_hud(&heroes, threshold, settings.min_valid_slots) {
            LOG.warning("Rejecting in-game frame: likely not a live Dota match");
            return Ok(None);
        }
        Ok(Some(json!({
            "heroes": heroes,
            "players": players(&heroes),
            "is_draft": false,
            "detection_source": "in_game",
            "source_type": source_type,
            "source": name,
        })))
    }

    /// Frames spread over a clip, `interval` being the duration divided by `parts`.
    async fn spread(&self, clip: &Clip, parts: i64) -> Result<Vec<String>, String> {
        let video = twitch::download(self.client, clip, &self.workshop.folder).await?;
        let interval = match clip.duration.filter(|duration| *duration != 0.0) {
            Some(duration) => {
                if parts == 0 {
                    return Err("division by zero".to_owned());
                }
                ((duration / parts as f64) as i64).max(1)
            }
            None => 5,
        };
        self.workshop.every(&video, clip, interval).await
    }

    /// The strategy screen, taken from the best of several frames.
    async fn strategy(
        &self,
        clip: Option<Clip>,
        mut paths: Vec<String>,
        origin: Origin<'_>,
        debug: bool,
    ) -> Result<Option<Value>, String> {
        let settings = self.recognizer.settings().clone();
        // The first frame alone would make the result depend on when the clip was taken.
        if let Some(clip) = clip.as_ref().filter(|_| paths.len() <= 1) {
            match self.spread(clip, settings.sample_frame_count).await {
                Ok(sampled) => {
                    for path in sampled {
                        if !paths.contains(&path) {
                            paths.push(path);
                        }
                    }
                    LOG.info(format!("Sampled {} frames across the clip", paths.len()));
                }
                Err(error) => {
                    LOG.warning(format!(
                        "Could not sample extra frames, using frame 0 only: {error}"
                    ));
                }
            }
        }

        let started = Instant::now();
        let recognizer = Arc::clone(&self.recognizer);
        let candidates = paths.clone();
        let (best, mut heroes) = self
            .workshop
            .run(move || {
                let load = |index: usize| picture::read(candidates[index].as_ref());
                let best = recognizer.best_frame(candidates.len(), load);
                let frame = best.index.filter(|_| best.usable()).and_then(load);
                let heroes = frame.map_or_else(Vec::new, |frame| recognizer.heroes(&frame, debug));
                (best, heroes)
            })
            .await?;
        let seconds = started.elapsed().as_secs_f64();
        let best_path = best.index.map(|index| paths[index].clone());

        let weak = |hero: &Hero| is_low_confidence(hero, settings.hero_confidence_threshold);
        if heroes.iter().any(weak) {
            let others = match &clip {
                Some(clip) => {
                    let parts = settings.rescan_frame_count + 1;
                    self.spread(clip, parts).await.unwrap_or_else(|error| {
                        LOG.warning(format!("Could not gather re-scan frames for clip: {error}"));
                        Vec::new()
                    })
                }
                None => paths.clone(),
            };
            let others: Vec<String> =
                others.into_iter().filter(|path| Some(path) != best_path.as_ref()).collect();
            if !others.is_empty() {
                LOG.info(format!(
                    "Re-scanning {} extra frame(s) for low-confidence slots",
                    others.len()
                ));
                let recognizer = Arc::clone(&self.recognizer);
                heroes = self
                    .workshop
                    .run(move || {
                        let frames = others.iter().filter_map(|path| picture::read(path.as_ref()));
                        recognizer.rescan(heroes, frames, debug)
                    })
                    .await?;
            }
        }

        let valid =
            is_valid_hud(&heroes, settings.hero_confidence_threshold, settings.min_valid_slots);
        if !heroes.is_empty() && !valid {
            LOG.warning("Rejecting frame: likely not a live Dota match");
            return Ok(None);
        }
        let Origin { source_type, name } = origin;
        if heroes.is_empty() {
            // A pick screen has no colour bars, but every name and rank in the top bar.
            let Some(path) = best_path else {
                LOG.warning("Neither heroes nor a pick-screen roster could be identified");
                return Ok(None);
            };
            let recognizer = Arc::clone(&self.recognizer);
            let picked = self
                .workshop
                .run(move || recognizer.pick_screen(&picture::read(path.as_ref())?))
                .await?;
            return Ok(picked.filter(|heroes| !heroes.is_empty()).map(|heroes| {
                json!({
                    "heroes": heroes,
                    "players": players(&heroes),
                    "is_draft": false,
                    "detection_source": "pick_screen",
                    "heroes_status": "waiting",
                    "source_type": source_type,
                    "source": name,
                })
            }));
        }

        sort(&mut heroes);
        mark_weak(&mut heroes, settings.hero_confidence_threshold);
        let recognizer = Arc::clone(&self.recognizer);
        let path = best_path.clone();
        let captains =
            self.workshop.run(move || recognizer.captains(&picture::read(path?.as_ref())?)).await?;
        let captains = captains.map_or_else(|| json!({}), |captains| json!(captains));
        Ok(Some(found(
            &best,
            &heroes,
            captains,
            &paths,
            seconds,
            Origin { source_type, name },
            debug,
        )))
    }
}

struct Origin<'a> {
    source_type: &'a str,
    name: &'a str,
}

/// The result of a strategy screen.
fn found(
    best: &BestFrame,
    heroes: &[Hero],
    captains: Value,
    paths: &[String],
    seconds: f64,
    origin: Origin<'_>,
    debug: bool,
) -> Value {
    let index = best.index.map_or(-1, |index| index as i64);
    let colors = best.colors.as_ref().map_or_else(|| json!({}), |colors| json!(colors));
    let mut result = json!({
        "heroes": heroes,
        "players": players(heroes),
        "captains": captains,
        "color_match_score": best.match_score,
        "color_match_percentage": format!("{}%", (best.match_score * 100.0) as i64),
        "processing_time": format!("{seconds:.2}s"),
        "frame_count": paths.len(),
        "best_frame_index": index,
        "source_type": origin.source_type,
        "source": origin.name,
        "best_frame_info": {
            "frame_index": index,
            "frame_path": best.index.map(|index| paths[index].as_str()),
            "match_score": best.match_score,
            "detected_colors": colors.clone(),
        },
    });
    if debug {
        result["detected_colors"] = colors;
    }
    result
}
