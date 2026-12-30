//! Frames of a live stream: the part of streamlink that finds the video of a channel, and
//! `capture_multiple_frames` of `stream_utils.py`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ORIGIN, REFERER, USER_AGENT};
use reqwest::Client;
use serde_json::{json, Value};

use super::frames::Workshop;
use super::log::Logger;
use super::picture;
use super::twitch::{BROWSER, CLIENT_ID};
use super::video::Video;
use crate::Recognizer;

const LOG: Logger = Logger("stream_utils");
const PLAYER: &str = "https://player.twitch.tv";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const TOKEN_HASH: &str = "ed230aa1e33e07eebb8928504583da78a5173989fadfb1ac94be06a04f3cdbe9";
const WANTED: &str = "1080p60";
const SKIPPED_FRAMES: u32 = 5;
const SECONDS_BETWEEN_FRAMES: u32 = 2;
const MAX_RETRIES: u32 = 5;
const READ_ATTEMPTS: u32 = 10;
/// Python reads five frames a second.
const FRAME_TIME: Duration = Duration::from_millis(200);

pub struct Twitch<'a> {
    pub client: &'a Client,
    pub gql_url: &'a str,
    pub usher_url: &'a str,
}

impl Twitch<'_> {
    /// The addresses of a channel's video, the one to use first. Empty if it is offline.
    async fn playlists(&self, channel: &str) -> Result<Vec<String>, String> {
        let failed = |error: reqwest::Error| error.without_url().to_string();
        let query = json!({
            "operationName": "PlaybackAccessToken",
            "extensions": { "persistedQuery": { "version": 1, "sha256Hash": TOKEN_HASH } },
            "variables": {
                "isLive": true,
                "login": channel,
                "isVod": false,
                "vodID": "",
                "playerType": "embed",
                "platform": "site",
            },
        });
        let response = self
            .client
            .post(self.gql_url)
            .header("Client-ID", CLIENT_ID)
            .header(USER_AGENT, BROWSER)
            .header(REFERER, PLAYER)
            .header(ORIGIN, PLAYER)
            .timeout(REQUEST_TIMEOUT)
            .json(&query)
            .send()
            .await
            .map_err(failed)?;
        let data: Value = response.json().await.map_err(failed)?;
        let token = &data["data"]["streamPlaybackAccessToken"];
        let (Some(value), Some(signature)) = (token["value"].as_str(), token["signature"].as_str())
        else {
            return match data["errors"][0]["message"].as_str().or(data["message"].as_str()) {
                Some(message) => Err(message.to_owned()),
                None => Ok(Vec::new()),
            };
        };
        let name: String = channel.to_lowercase();
        let random = uuid::Uuid::new_v4().as_u128() % 999_999;
        let url =
            format!("{}/api/v2/channel/hls/{name}.m3u8", self.usher_url.trim_end_matches('/'));
        let response = self
            .client
            .get(url)
            .query(&[
                ("platform", "web"),
                ("p", &random.to_string()),
                ("allow_source", "true"),
                ("allow_audio_only", "true"),
                ("playlist_include_framerate", "true"),
                ("multigroup_video", "true"),
                ("supported_codecs", "h264"),
                ("sig", signature),
                ("token", value),
                ("fast_bread", "True"),
            ])
            .header(USER_AGENT, BROWSER)
            .header(REFERER, PLAYER)
            .header(ORIGIN, PLAYER)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(failed)?;
        let text = response.error_for_status().map_err(failed)?.text().await.map_err(failed)?;
        Ok(ordered(&text))
    }
}

/// The attributes of an HLS tag, such as `NAME="720p60",FRAME-RATE=60.000`.
fn attributes(list: &str) -> HashMap<&str, &str> {
    let mut found = HashMap::new();
    let mut rest = list;
    while let Some((name, after)) = rest.split_once('=') {
        let (value, next) = match after.strip_prefix('"') {
            Some(quoted) => match quoted.split_once('"') {
                Some((value, next)) => (value, next.trim_start_matches(',')),
                None => (quoted, ""),
            },
            None => after.split_once(',').unwrap_or((after, "")),
        };
        found.insert(name.trim(), value);
        rest = next;
    }
    found
}

/// How streamlink ranks a quality by its name, such as `1080p60`.
fn weight(name: &str) -> f64 {
    let number = |text: &str| text.parse::<f64>().unwrap_or(0.0);
    let name = name.split_once(' ').map_or(name, |(name, _)| name);
    match name.split_once('p') {
        Some((height, rate)) => number(height) + number(rate),
        None => number(name.trim_end_matches('k')) / 2.8,
    }
}

/// The streams of a master playlist: `1080p60` if there is one, then from best to worst.
fn ordered(playlist: &str) -> Vec<String> {
    let mut names = HashMap::new();
    let mut streams: Vec<(String, String)> = Vec::new();
    let mut pending = None;
    for line in playlist.lines().map(str::trim) {
        if let Some(list) = line.strip_prefix("#EXT-X-MEDIA:") {
            let found = attributes(list);
            if let (Some(group), Some(name)) = (found.get("GROUP-ID"), found.get("NAME")) {
                names.insert((*group).to_owned(), (*name).to_owned());
            }
        } else if let Some(list) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let found = attributes(list);
            let named = found.get("VIDEO").and_then(|group| names.get(*group)).cloned();
            let measured = found.get("RESOLUTION").and_then(|size| {
                let height = size.split_once('x')?.1;
                let rate: f64 = found.get("FRAME-RATE").and_then(|r| r.parse().ok()).unwrap_or(0.0);
                let rate = if rate > 30.0 { format!("{rate:.0}") } else { String::new() };
                Some(format!("{height}p{rate}"))
            });
            pending = Some(named.or(measured).unwrap_or_default());
        } else if !line.is_empty() && !line.starts_with('#') {
            if let Some(name) = pending.take() {
                streams.push((name, line.to_owned()));
            }
        }
    }
    let wanted = |name: &str| name == WANTED || name.starts_with("1080p60 ");
    streams.sort_by(|a, b| {
        wanted(&b.0).cmp(&wanted(&a.0)).then(weight(&b.0).total_cmp(&weight(&a.0)))
    });
    streams.into_iter().map(|(_, url)| url).collect()
}

/// Saves `count` frames of a live stream, two seconds apart, and returns their paths. Frames
/// that show an advert or a loading screen are passed over.
pub async fn capture(
    twitch: &Twitch<'_>,
    workshop: &Workshop,
    recognizer: Arc<Recognizer>,
    username: &str,
    count: i64,
) -> Vec<String> {
    // The name goes into file names.
    if username.contains(['/', '\\']) {
        return Vec::new();
    }
    let urls = match twitch.playlists(username).await {
        Ok(urls) => urls,
        Err(error) => {
            LOG.error(format!("Error getting stream URL: {error}"));
            Vec::new()
        }
    };
    if urls.is_empty() {
        LOG.error(format!("Could not get stream URL for {username}"));
        return Vec::new();
    }
    let session = jiff::Timestamp::now().as_second();
    let prefix = workshop.frames().join(format!("{username}_{session}_frame_"));
    let _ = std::fs::create_dir_all(workshop.frames());
    let open = tokio::task::spawn_blocking(move || urls.iter().find_map(|url| Video::open(url)));
    let Ok(Some(mut video)) = open.await else {
        LOG.error(format!("Failed to open the stream of {username}"));
        return Vec::new();
    };

    let prefix = prefix.to_string_lossy().into_owned();
    let mut paths = Vec::new();
    for _ in 0..SKIPPED_FRAMES {
        video = grab(video).await.0;
        tokio::time::sleep(FRAME_TIME).await;
    }
    let mut retries = MAX_RETRIES;
    for index in 0..count {
        let path = format!("{prefix}{index}.jpg");
        let mut failures = 0;
        while retries > 0 && failures < READ_ATTEMPTS {
            // Waiting for the stream takes no share of the CPU.
            let (back, grabbed) = grab(video).await;
            let recognizer = Arc::clone(&recognizer);
            let target = path.clone();
            let read = workshop
                .run(move || {
                    let mut video = back;
                    let frame = if grabbed { video.retrieve() } else { None };
                    let read = frame.map(|frame| {
                        if recognizer.is_preparing_screen(&frame) {
                            Ok(false)
                        } else {
                            picture::write_jpeg(target.as_ref(), &frame).map(|()| true)
                        }
                    });
                    (video, read)
                })
                .await;
            let Ok((back, read)) = read else { return paths };
            video = back;
            match read {
                Some(Ok(true)) => {
                    LOG.info(format!("Frame {}/{count} captured", index + 1));
                    paths.push(path.clone());
                    retries = MAX_RETRIES;
                    break;
                }
                Some(Ok(false)) => {
                    LOG.warning(format!("Frame {} is a 'preparing' screen", index + 1));
                    retries -= 1;
                    failures = 0;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Some(Err(error)) => {
                    LOG.error(format!("Error capturing frames: {error}"));
                    return Vec::new();
                }
                None => {
                    // Python retries for ever when a stream ends.
                    failures += 1;
                    tokio::time::sleep(FRAME_TIME).await;
                }
            }
        }
        let captured = paths.last() == Some(&path);
        if captured && index + 1 < count {
            for _ in 0..SECONDS_BETWEEN_FRAMES * 5 {
                video = grab(video).await.0;
                tokio::time::sleep(FRAME_TIME).await;
            }
        }
    }
    if paths.is_empty() {
        LOG.error("Failed to capture any frames");
    }
    paths
}

/// Reads past one frame.
async fn grab(mut video: Video) -> (Video, bool) {
    let task = tokio::task::spawn_blocking(move || {
        let grabbed = video.grab();
        (video, grabbed)
    });
    task.await.unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist(qualities: &[(&str, &str, &str, &str)]) -> String {
        let mut text = "#EXTM3U\n".to_owned();
        for (group, name, resolution, rate) in qualities {
            text += &format!(
                "#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"{group}\",NAME=\"{name}\"\n\
                 #EXT-X-STREAM-INF:BANDWIDTH=1,CODECS=\"a,b\",RESOLUTION={resolution},\
                 VIDEO=\"{group}\",FRAME-RATE={rate}\nhttps://x/{group}\n"
            );
        }
        text
    }

    #[test]
    fn prefers_1080p60_and_then_the_best() {
        let text = playlist(&[
            ("chunked", "1080p60 (source)", "1920x1080", "60.000"),
            ("720p60", "720p60", "1280x720", "60.000"),
        ]);
        assert_eq!(ordered(&text), ["https://x/chunked", "https://x/720p60"]);
        let low = playlist(&[
            ("chunked", "480p30 (source)", "852x480", "30.000"),
            ("720p60", "720p60", "1280x720", "60.000"),
            ("720p30", "720p", "1280x720", "30.000"),
        ]);
        assert_eq!(ordered(&low), ["https://x/720p60", "https://x/720p30", "https://x/chunked"]);
        assert!(ordered("#EXTM3U\n").is_empty());
    }
}
