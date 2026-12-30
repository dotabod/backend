//! Takes frames of clips to JPEG files, as `download_single_frame` and `extract_frames` of
//! `clip_utils.py` do.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use reqwest::header::{RANGE, USER_AGENT};
use reqwest::{Client, Response, StatusCode};
use tokio::sync::Semaphore;

use super::log::Logger;
use super::picture;
use super::twitch::{self, Clip, BROWSER};
use super::video::Video;
use crate::Image;

const LOG: Logger = Logger("clip_utils");
const WIDTH: usize = 1920;
const HEIGHT: usize = 1080;
const MEGABYTE: u64 = 1024 * 1024;

/// Where clips and frames are kept, and what limits the work on the CPU.
#[derive(Clone)]
pub struct Workshop {
    /// `temp`, with `frames` inside.
    pub folder: PathBuf,
    pub cpu: Arc<Semaphore>,
}

impl Workshop {
    pub fn frames(&self) -> PathBuf {
        self.folder.join("frames")
    }

    /// Runs work for the CPU on another thread, so that the server keeps answering.
    pub async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, String> {
        let _permit = self.cpu.acquire().await.map_err(|error| error.to_string())?;
        tokio::task::spawn_blocking(work).await.map_err(|error| error.to_string())
    }

    /// The first frame of a clip, downloading only as much of it as is needed.
    pub async fn first_frame(&self, client: &Client, clip: &Clip) -> Result<String, String> {
        std::fs::create_dir_all(self.frames()).map_err(|error| error.to_string())?;
        let path = self.frames().join(format!("{}.jpg", clip.id));
        let text = path.to_string_lossy().into_owned();
        if path.exists() {
            LOG.info(format!("Frame already exists at {text}, reusing it"));
            return Ok(text);
        }
        let frame = self.fetch_first_frame(client, clip).await.inspect_err(|error| {
            LOG.error(format!("Error extracting single frame: {error}"));
        })?;
        self.run(move || picture::write_jpeg(&path, &frame))
            .await?
            .map_err(|error| error.to_string())?;
        LOG.info(format!("Successfully extracted first frame to {text}"));
        Ok(text)
    }

    async fn fetch_first_frame(&self, client: &Client, clip: &Clip) -> Result<Image, String> {
        let temporary = tempfile::Builder::new()
            .suffix(".mp4")
            .tempfile()
            .map_err(|error| error.to_string())?
            .into_temp_path();
        let path = temporary.to_path_buf();
        let request = |end: Option<u64>| {
            let request = client.get(&clip.download_url).header(USER_AGENT, BROWSER);
            match end {
                Some(end) => request.header(RANGE, format!("bytes=0-{end}")),
                None => request,
            }
        };
        let fetch = |end| async move {
            request(end).send().await.map_err(|error| error.without_url().to_string())
        };
        let save = |response: Response| async {
            twitch::save(response, &path).await.map_err(|error| error.to_string())
        };

        let mut response = fetch(Some(512 * 1024 - 1)).await?;
        if response.status() != StatusCode::PARTIAL_CONTENT {
            LOG.warning(format!(
                "Server doesn't support range requests (status: {}). Falling back to \
                 alternative method.",
                response.status().as_u16()
            ));
            response = fetch(Some(5 * MEGABYTE - 1)).await?;
        }
        save(response).await?;

        let mut opened = self.probe(&path).await?;
        match opened {
            // The index of the clip is further in than what arrived.
            Probe::Closed => {
                for size in [10, 20] {
                    LOG.warning("Couldn't open video, downloading more data");
                    save(fetch(Some(size * MEGABYTE - 1)).await?).await?;
                    opened = self.probe(&path).await?;
                    if !matches!(opened, Probe::Closed) {
                        break;
                    }
                }
            }
            Probe::NoFrame => {
                LOG.info("Header downloaded but can't read frames yet, downloading more data");
                save(fetch(Some(10 * MEGABYTE)).await?).await?;
                opened = self.probe(&path).await?;
                if matches!(opened, Probe::NoFrame) {
                    opened = Probe::Closed;
                }
            }
            Probe::Frame(_) => {}
        }
        match opened {
            Probe::Frame(frame) => return Ok(frame),
            // Opened after more data, but not read yet.
            Probe::NoFrame => {}
            Probe::Closed => {
                LOG.warning("Optimized approaches failed. Downloading entire clip as last resort.");
                let response = fetch(None).await?.error_for_status();
                save(response.map_err(|error| error.without_url().to_string())?).await?;
            }
        }
        let shown = path.to_string_lossy().into_owned();
        let file = path.clone();
        self.run(move || {
            let mut video = Video::open(&file.to_string_lossy()).ok_or_else(|| {
                format!("Could not open video file even after downloading the entire clip: {shown}")
            })?;
            let frame = video.read().or_else(|| {
                [1, 5, 10, 30].iter().find_map(|&position| {
                    video.seek(position);
                    video.read()
                })
            });
            let frame = frame.ok_or("Could not read any frames from the video")?;
            Ok(full_size(frame))
        })
        .await?
    }

    async fn probe(&self, path: &Path) -> Result<Probe, String> {
        let path = path.to_string_lossy().into_owned();
        self.run(move || match Video::open(&path) {
            None => Probe::Closed,
            Some(mut video) => match video.read() {
                Some(frame) => Probe::Frame(full_size(frame)),
                None => Probe::NoFrame,
            },
        })
        .await
    }

    /// Frames every `interval` seconds, counted back from the end of the clip. Frames that are
    /// already there for this clip are used as they are.
    pub async fn every(
        &self,
        video_path: &str,
        clip: &Clip,
        interval: i64,
    ) -> Result<Vec<String>, String> {
        let folder = self.frames();
        let name = Path::new(video_path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let clip_id = name.split('.').next().unwrap_or_default().to_owned();
        let resize = clip.quality != "1080";
        let video_path = video_path.to_owned();
        self.run(move || {
            std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
            let existing = frames_of(&folder, &clip_id);
            if !existing.is_empty() {
                LOG.info(format!(
                    "Found {} existing frames for this clip, reusing them",
                    existing.len()
                ));
                return Ok(existing);
            }
            extract(&video_path, &folder, &clip_id, interval, resize)
                .inspect_err(|error| LOG.error(format!("Error extracting frames: {error}")))
        })
        .await?
    }
}

enum Probe {
    /// The file cannot be opened.
    Closed,
    /// It opens, but holds no whole frame.
    NoFrame,
    Frame(Image),
}

fn full_size(frame: Image) -> Image {
    if (frame.width(), frame.height()) == (WIDTH, HEIGHT) {
        frame
    } else {
        frame.resize_lanczos4(WIDTH, HEIGHT)
    }
}

fn frames_of(folder: &Path, clip_id: &str) -> Vec<String> {
    let prefix = format!("{clip_id}_frame_");
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(&prefix) && name.ends_with(".jpg"))
        .collect();
    names.sort_unstable();
    names.iter().map(|name| folder.join(name).to_string_lossy().into_owned()).collect()
}

fn extract(
    video_path: &str,
    folder: &Path,
    clip_id: &str,
    interval: i64,
    resize: bool,
) -> Result<Vec<String>, String> {
    let mut video = Video::open(video_path)
        .ok_or_else(|| format!("Could not open video file: {video_path}"))?;
    let fps = video.fps();
    let duration = if fps > 0.0 { video.frame_count() as f64 / fps } else { 0.0 };
    let mut timestamps = Vec::new();
    let mut time = duration;
    while time >= 0.0 {
        timestamps.push(time);
        time -= interval as f64;
    }
    timestamps.reverse();
    LOG.info(format!("Extracting {} frames", timestamps.len()));
    let mut paths = Vec::new();
    for (index, time) in timestamps.into_iter().enumerate() {
        video.seek((time * fps) as i64);
        let Some(mut frame) = video.read() else {
            LOG.warning(format!("Could not read frame at timestamp {time}s"));
            continue;
        };
        if resize {
            frame = full_size(frame);
        }
        let path = folder.join(format!("{clip_id}_frame_{index:05}.jpg"));
        picture::write_jpeg(&path, &frame).map_err(|error| error.to_string())?;
        paths.push(path.to_string_lossy().into_owned());
    }
    Ok(paths)
}
