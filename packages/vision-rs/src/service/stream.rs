//! Frames of a live stream: the part of streamlink that finds the video of a channel, and
//! `capture_multiple_frames` of `stream_utils.py`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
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
static WEIGHED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\d+)(k|p)(\d+)?(\+)?(?:[a_](\d+)k)?(_alt(\d)?)?$").expect("a valid pattern")
});
const PLAYER: &str = "https://player.twitch.tv";
/// streamlink adds `sys.maxsize >> 16` to the weight of video that is not upright. The sum is
/// too large to keep the small penalty of an `_alt` name, so the two rank the same.
const LANDSCAPE: f64 = (i64::MAX >> 16) as f64;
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
        let response = response.error_for_status().map_err(failed)?;
        let base = response.url().clone();
        let text = response.text().await.map_err(failed)?;
        let absolute = |url: String| base.join(&url).map(String::from).ok();
        Ok(ordered(&text).into_iter().filter_map(absolute).collect())
    }
}

/// The attributes of an HLS tag, such as `BANDWIDTH=1,FRAME-RATE=60.000`.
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

/// The name that streamlink's Twitch plugin gives a rendition.
fn name_of(attributes: &HashMap<&str, &str>) -> Option<String> {
    let given = |name| attributes.get(name).copied().unwrap_or_default();
    let rate: Option<f64> = given("FRAME-RATE").parse().ok();
    let size = given("RESOLUTION").split_once('x');
    let height: Option<u32> = size.and_then(|(_, height)| height.parse().ok()).filter(|&h| h > 0);
    let pixels = |rate: Option<f64>| {
        let rate = rate.map_or_else(String::new, |rate| rate.ceil().to_string());
        height.map(|height| format!("{height}p{rate}"))
    };
    let upright = given("IVS-GROUPS").eq_ignore_ascii_case("portrait");
    if let Some(pixels) = pixels(rate).filter(|_| upright) {
        return Some(format!("{pixels}_portrait"));
    }
    let id = given("STABLE-VARIANT-ID").to_lowercase();
    if id.starts_with("audio") {
        return Some("audio_only".to_owned());
    }
    if !id.is_empty() {
        return Some(id);
    }
    // Only fast video says its rate here.
    pixels(rate.filter(|&rate| rate > 30.0)).or_else(|| {
        let bits: u64 = given("BANDWIDTH").parse().ok().filter(|&bits| bits > 0)?;
        Some(format!("{}k", bits / 1000))
    })
}

/// How streamlink ranks a name such as `1080p60` or `720p_alt`. Other names come last.
fn weight(name: &str) -> f64 {
    let Some(found) = WEIGHED.captures(name) else { return LANDSCAPE };
    let number = |group| found.get(group).and_then(|text| text.as_str().parse::<f64>().ok());
    let value = |group| number(group).unwrap_or(0.0);
    let alternate = found.get(6).map_or(0.0, |_| 0.01 * number(7).unwrap_or(1.0));
    let size = if &found[2] == "k" {
        value(1) / 2.8
    } else {
        let plus = if found.get(4).is_some() { 1.0 } else { 0.0 };
        value(1) + value(3) + plus + value(5) / 2.8
    };
    LANDSCAPE + (size - alternate)
}

/// Adds a stream as streamlink adds one whose name is taken: with `_alt`, twice at most.
fn free_name(mut name: String, streams: &[(String, String)]) -> Option<String> {
    let taken = |name: &str| streams.iter().any(|(held, _)| held == name);
    if taken(&name) {
        name.push_str("_alt");
        let others = streams.iter().filter(|(held, _)| held.starts_with(&name)).count();
        if others >= 2 {
            return None;
        }
        if others > 0 {
            name += &(others + 1).to_string();
        }
    }
    Some(name)
}

/// The videos of a master playlist, the one that Python opens first: `1080p60` if there is
/// one, else the best. Audio and upright video are never the best.
fn ordered(playlist: &str) -> Vec<String> {
    let mut parsed: Vec<(String, String)> = Vec::new();
    let mut pending = None;
    for line in playlist.lines().map(str::trim) {
        if let Some(list) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            pending = name_of(&attributes(list));
        } else if !line.is_empty() && !line.starts_with('#') {
            let Some(name) = pending.take() else { continue };
            if let Some(name) = free_name(name, &parsed) {
                parsed.push((name, line.to_owned()));
            }
        }
    }
    // streamlink names them again, and cuts a name at the first odd character. Where two
    // names become one, the later stream takes it.
    let odd = |c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '+';
    let mut streams: Vec<(String, String)> = Vec::new();
    for (name, url) in parsed {
        let name = name.strip_suffix("_alt").unwrap_or(&name).to_owned();
        let Some(mut name) = free_name(name, &streams) else { continue };
        name.truncate(name.find(odd).unwrap_or(name.len()));
        match streams.iter_mut().find(|(held, _)| *held == name) {
            Some(found) => found.1 = url,
            None => streams.push((name, url)),
        }
    }
    streams.retain(|(name, _)| {
        !name.is_empty() && !name.starts_with("audio") && !name.ends_with("_portrait")
    });
    // Of two that rank the same, Python takes the later one.
    streams.reverse();
    streams.sort_by(|a, b| {
        (b.0 == WANTED).cmp(&(a.0 == WANTED)).then(weight(&b.0).total_cmp(&weight(&a.0)))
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

    fn playlist(renditions: &[(&str, &str)]) -> String {
        let mut text = "#EXTM3U\n".to_owned();
        for (attributes, url) in renditions {
            text += &format!("#EXT-X-STREAM-INF:CODECS=\"a,b\",{attributes}\n{url}\n");
        }
        text
    }

    #[test]
    fn prefers_1080p60_and_then_the_best() {
        let text = playlist(&[
            ("STABLE-VARIANT-ID=\"720p60\"", "a"),
            ("STABLE-VARIANT-ID=\"1080p60\"", "b"),
        ]);
        assert_eq!(ordered(&text), ["b", "a"]);
        // Without an ID the size gives the name, and the rate only above 30.
        let unnamed = playlist(&[
            ("RESOLUTION=852x480,FRAME-RATE=30.000", "a"),
            ("RESOLUTION=1280x720,FRAME-RATE=59.940", "b"),
            ("RESOLUTION=1280x720,FRAME-RATE=30.000", "c"),
        ]);
        assert_eq!(ordered(&unnamed), ["b", "c", "a"]);
        assert!(ordered("#EXTM3U\n").is_empty());
    }

    #[test]
    fn chooses_what_streamlink_chooses() {
        let cases = include_str!("../../data/streams.json");
        let cases: Vec<(String, Option<String>)> = serde_json::from_str(cases).expect("cases");
        for (text, chosen) in cases {
            assert_eq!(ordered(&text).first(), chosen.as_ref(), "{text}");
        }
    }

    #[test]
    fn passes_over_audio_and_upright_video() {
        let text = playlist(&[
            ("RESOLUTION=1080x1920,FRAME-RATE=60,IVS-GROUPS=\"portrait\"", "upright"),
            ("STABLE-VARIANT-ID=\"audio_only\"", "audio"),
            ("STABLE-VARIANT-ID=\"chunked\"", "source"),
            ("STABLE-VARIANT-ID=\"480p30\"", "a"),
            ("STABLE-VARIANT-ID=\"480p30\"", "b"),
            ("STABLE-VARIANT-ID=\"480p30\"", "c"),
            ("STABLE-VARIANT-ID=\"480p30\"", "d"),
        ]);
        // `_alt` ranks with the plain name, and `_alt2` below both.
        assert_eq!(ordered(&text), ["b", "a", "c", "source"]);
    }
}
