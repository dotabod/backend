//! Looks up a clip on Twitch and downloads it, as `clip_utils.py` does.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use regex::Regex;
use reqwest::header::{RANGE, USER_AGENT};
use reqwest::{Client, Response, StatusCode};
use serde_json::{json, Value};

use super::json::truthy;
use super::log::Logger;

const LOG: Logger = Logger("clip_utils");
pub const CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
pub const BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36";
/// Python waits for ever here, which would hold a worker.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_DELAY: f64 = 2.0;
const MAX_RETRY_DELAY: f64 = 15.0;
/// The full query, because Twitch changes the hashes of its stored ones.
const CLIP_QUERY: &str = "query VideoAccessToken_Clip($slug: ID!) { clip(slug: $slug) { id \
    playbackAccessToken(params: {platform: \"web\", playerBackend: \"mediaplayer\", \
    playerType: \"site\"}) { signature value } videoQualities { sourceURL quality frameRate } \
    durationSeconds title broadcaster { displayName } createdAt } }";
/// What `urllib.parse.quote` leaves as it is.
const QUOTE: &AsciiSet =
    &NON_ALPHANUMERIC.remove(b'_').remove(b'.').remove(b'-').remove(b'~').remove(b'/');

pub const NOT_FOUND: &str = "Clip not found or inaccessible";
pub const NOT_RENDERED: &str = "Clip renditions not yet available";

// An ID goes into file names. It cannot leave the folder, because it can hold no slash.
static CLIP_URL: LazyLock<Regex> =
    LazyLock::new(|| regex(r"clips\.twitch\.tv/([^/\s\-]+)(?:-([^/\s]+))?"));
static QUALITY_PATH: LazyLock<Regex> = LazyLock::new(|| regex(r"/(\d+)/index\.mp4"));

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the patterns are valid")
}

/// What a lookup of a clip says.
#[derive(Debug, Clone)]
pub struct Clip {
    pub id: String,
    pub download_url: String,
    /// Seconds.
    pub duration: Option<f64>,
    pub broadcaster: Value,
    /// Such as `"1080"`.
    pub quality: Value,
}

/// The ID in the address of a clip.
pub fn clip_id(url: &str) -> Result<String, String> {
    let found = CLIP_URL
        .captures(url)
        .ok_or_else(|| format!("Could not extract clip ID from URL: {url}"))?;
    Ok(match found.get(2) {
        Some(rest) => format!("{}-{}", &found[1], rest.as_str()),
        None => found[1].to_owned(),
    })
}

/// Why one attempt at a lookup failed.
enum Attempt {
    /// Twitch knows the clip, but cannot serve it yet.
    Unfinished,
    Failed(String),
}

/// Looks a clip up. Twitch's public API learns of a new clip tens of seconds late, so this
/// retries for a while.
pub async fn lookup(
    client: &Client,
    gql_url: &str,
    url: &str,
    max_retries: u32,
) -> Result<Clip, String> {
    let id = clip_id(url)?;
    let mut delay = RETRY_DELAY;
    let mut retry = 0;
    loop {
        LOG.info(format!(
            "Sending GQL request for clip: {id} (attempt {}/{max_retries})",
            retry + 1
        ));
        let last = retry + 1 >= max_retries;
        match attempt(client, gql_url, &id).await {
            Ok(clip) => return Ok(clip),
            Err(Attempt::Unfinished) if !last => {
                LOG.warning(format!("Missing playback token or qualities for clip: {id}"));
                tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                delay *= 1.5;
            }
            Err(Attempt::Unfinished) => {
                let error =
                    format!("Could not obtain playback token or video qualities for clip: {id}");
                LOG.error(&error);
                return Err(error);
            }
            Err(Attempt::Failed(error)) if !last => {
                LOG.warning(format!(
                    "Error on attempt {}/{max_retries}: {error}. Waiting {delay} seconds before \
                     retry.",
                    retry + 1
                ));
                tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                delay = (delay * 1.5).min(MAX_RETRY_DELAY);
            }
            Err(Attempt::Failed(error)) => {
                LOG.error(format!(
                    "Error getting clip details using API after {max_retries} attempts: {error}"
                ));
                return Err(error);
            }
        }
        retry += 1;
    }
}

async fn attempt(client: &Client, gql_url: &str, id: &str) -> Result<Clip, Attempt> {
    let failed = |error: reqwest::Error| Attempt::Failed(error.without_url().to_string());
    let query = json!({
        "operationName": "VideoAccessToken_Clip",
        "query": CLIP_QUERY,
        "variables": { "slug": id },
    });
    let response = client
        .post(gql_url)
        .header("Client-ID", CLIENT_ID)
        .header(USER_AGENT, BROWSER)
        .timeout(LOOKUP_TIMEOUT)
        .json(&query)
        .send()
        .await
        .map_err(failed)?;
    let data: Value = response.error_for_status().map_err(failed)?.json().await.map_err(failed)?;
    let clip = &data["data"]["clip"];
    if !truthy(clip) {
        LOG.error(format!("Clip data not found in response: {data}"));
        return Err(Attempt::Failed(format!("{NOT_FOUND}: {id}")));
    }
    let token = &clip["playbackAccessToken"];
    let qualities = &clip["videoQualities"];
    if !truthy(token) || !truthy(qualities) {
        return Err(Attempt::Unfinished);
    }
    let (download_url, quality) = available_file(client, qualities, token).await?;
    LOG.info(format!("Selected quality: {quality}p"));
    Ok(Clip {
        id: id.to_owned(),
        download_url,
        duration: clip["durationSeconds"].as_f64(),
        broadcaster: clip["broadcaster"]["displayName"].clone(),
        quality,
    })
}

/// The best file that exists. Twitch lists qualities whose file was never made, so each is
/// asked for one byte. The address in the token is the last resort.
async fn available_file(
    client: &Client,
    qualities: &Value,
    token: &Value,
) -> Result<(String, Value), Attempt> {
    let missing = || Attempt::Failed("No playback token".to_owned());
    let value = token["value"].as_str().ok_or_else(missing)?;
    let signature = token["signature"].as_str().ok_or_else(missing)?;
    let signed = |source: &str| {
        format!("{source}?token={}&sig={signature}", utf8_percent_encode(value, QUOTE))
    };
    let mut candidates: Vec<(String, Value)> = qualities
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|quality| {
            let source = quality["sourceURL"].as_str().filter(|url| url.starts_with("http"))?;
            Some((signed(source), quality["quality"].clone()))
        })
        .collect();
    let in_token: Option<Value> = serde_json::from_str(value).ok();
    let clip_uri = in_token.as_ref().and_then(|value| value["clip_uri"].as_str());
    if let Some(uri) = clip_uri.filter(|uri| uri.starts_with("http")) {
        let fallback = signed(uri);
        if candidates.iter().all(|(url, _)| *url != fallback) {
            let quality = QUALITY_PATH.captures(uri).map(|found| found[1].to_owned());
            candidates.push((fallback, quality.into()));
        }
    }
    if candidates.is_empty() {
        return Err(Attempt::Failed("No valid sourceURL or clip_uri available for clip".into()));
    }
    for (url, quality) in candidates {
        let probe = client
            .get(&url)
            .header(RANGE, "bytes=0-0")
            .header(USER_AGENT, BROWSER)
            .timeout(PROBE_TIMEOUT)
            .send()
            .await;
        match probe {
            Ok(response) if response.status() == StatusCode::NOT_FOUND => {
                LOG.warning(format!(
                    "Rendition missing (404) for quality {quality}, trying next candidate"
                ));
            }
            Ok(_) => return Ok((url, quality)),
            Err(error) => LOG.warning(format!(
                "Probe failed for quality {quality}: {}; trying next candidate",
                error.without_url()
            )),
        }
    }
    Err(Attempt::Failed(format!(
        "{NOT_RENDERED} (all candidates returned 404); clip is likely still transcoding"
    )))
}

/// Writes the body of a response to a file, whatever its status.
pub async fn save(mut response: Response, path: &Path) -> io::Result<()> {
    let mut file = File::create(path)?;
    while let Some(chunk) =
        response.chunk().await.map_err(|error| io::Error::other(error.without_url()))?
    {
        file.write_all(&chunk)?;
    }
    Ok(())
}

/// Downloads a whole clip to `folder`, or keeps an earlier complete download. A file under its
/// final name is always complete.
pub async fn download(client: &Client, clip: &Clip, folder: &Path) -> Result<String, String> {
    let path = folder.join(format!("{}.mp4", clip.id));
    let text = path.to_string_lossy().into_owned();
    if path.exists() {
        LOG.info(format!("Clip already exists at {text}, skipping download"));
        return Ok(text);
    }
    // The suffix lets the cleanup remove what a crash leaves.
    let partial = folder.join(format!("{}.part.mp4", uuid::Uuid::new_v4().simple()));
    let written = async {
        let response = client.get(&clip.download_url).send().await;
        let response = response.and_then(Response::error_for_status);
        let response = response.map_err(|error| error.without_url().to_string())?;
        save(response, &partial).await.map_err(|error| error.to_string())?;
        std::fs::rename(&partial, &path).map_err(|error| error.to_string())
    };
    match written.await {
        Ok(()) => Ok(text),
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            LOG.error(format!("Error downloading clip: {error}"));
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_id_of_a_clip_url() {
        for (url, id) in [
            ("https://clips.twitch.tv/Wasabi-I2pCrWZFkn_EFiZi", "Wasabi-I2pCrWZFkn_EFiZi"),
            ("https://clips.twitch.tv/Plain?x=1", "Plain?x=1"),
            ("https://clips.twitch.tv/a-b-c/d", "a-b-c"),
        ] {
            assert_eq!(clip_id(url).unwrap(), id);
        }
        assert!(clip_id("https://www.twitch.tv/someone").is_err());
    }
}
