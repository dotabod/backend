//! What the streamer listens to, from Last.fm. Port of `song.ts`.

use std::env;
use std::future::Future;
use std::time::Duration;

use dotabod_common::log;
use reqwest::Client;
use serde_json::{json, Value};

use super::answers::Ask;

const TIMEOUT: Duration = Duration::from_secs(10);

pub trait Moderator: Sync {
    /// The text without slurs. `None` if nothing is left of it.
    fn moderate(&self, text: &str) -> impl Future<Output = Option<String>> + Send;
}

pub struct LastFm {
    http: Client,
    url: String,
    key: String,
}

struct Track {
    artist: String,
    title: String,
    album: String,
}

enum Error {
    /// Last.fm answered with an error, such as for an unknown user.
    Refused {
        code: f64,
        reason: String,
    },
    Failed(String),
}

impl LastFm {
    pub fn new(url: &str, key: &str) -> Result<Self, reqwest::Error> {
        let http = Client::builder().timeout(TIMEOUT).build()?;
        Ok(Self { http, url: url.to_owned(), key: key.to_owned() })
    }

    /// Without `LASTFM_API_KEY` every answer is that something went wrong.
    pub fn from_env() -> Result<Self, reqwest::Error> {
        let url = env::var("LASTFM_URL").ok().filter(|url| !url.is_empty());
        let url = url.as_deref().unwrap_or("https://ws.audioscrobbler.com/2.0/");
        Self::new(url, &env::var("LASTFM_API_KEY").unwrap_or_default())
    }

    async fn playing(&self, user: &str) -> Result<Option<Track>, Error> {
        let query = [
            ("method", "user.getrecenttracks"),
            ("user", user),
            ("api_key", &self.key),
            ("format", "json"),
            ("limit", "1"),
        ];
        // The address holds the key.
        let failed = |error: reqwest::Error| Error::Failed(error.without_url().to_string());
        let response = self.http.get(&self.url).query(&query).send().await.map_err(failed)?;
        let answer: Value = response.json().await.map_err(failed)?;
        if let (Some(code), Some(reason)) = (answer["error"].as_f64(), answer["message"].as_str()) {
            return Err(Error::Refused { code, reason: reason.to_owned() });
        }
        let unexpected = || Error::Failed("unexpected answer".to_owned());
        let tracks = answer["recenttracks"]["track"].as_array().ok_or_else(unexpected)?;
        let Some(track) = tracks.first() else { return Ok(None) };
        let text = |value: &Value| value.as_str().and_then(decode).ok_or_else(unexpected);
        let found = Track {
            artist: text(&track["artist"]["#text"])?,
            title: text(&track["name"])?,
            album: text(&track["album"]["#text"])?,
        };
        Ok((track["@attr"]["nowplaying"] == "true").then_some(found))
    }
}

pub async fn answer(ask: &Ask<'_>, last_fm: &LastFm, moderator: &impl Moderator) -> String {
    let subscription = ask.streamer.subscription.as_ref();
    let user = ask.streamer.settings.get("lastFmUsername", subscription);
    let Some(user) = user.as_str().filter(|user| !user.is_empty()) else {
        return ask.t("lastFmNotConfigured", json!({}));
    };
    let failed = || ask.t("songError", json!({}));
    if last_fm.key.is_empty() {
        return failed();
    }
    let track = match last_fm.playing(user).await {
        Ok(Some(track)) => track,
        Ok(None) => return ask.t("songNotPlaying", json!({})),
        Err(Error::Refused { code, reason }) => {
            let fields = json!({ "code": code, "reason": reason });
            log::warn("Last.fm refused the request", fields);
            return failed();
        }
        Err(Error::Failed(error)) => {
            log::error("Error fetching Last.fm data", json!({ "error": error }));
            return failed();
        }
    };
    let or_unknown = |text: Option<String>| {
        text.filter(|text| !text.is_empty()).unwrap_or_else(|| "Unknown".to_owned())
    };
    let (artist, title) = (or_unknown(Some(track.artist)), or_unknown(Some(track.title)));
    let (artist, title, album) = tokio::join!(
        moderator.moderate(&artist),
        moderator.moderate(&title),
        moderator.moderate(&track.album),
    );
    let album = album.filter(|album| !album.is_empty()).map(|album| format!(" [{album}]"));
    let options = json!({
        "album": album.unwrap_or_default(),
        "artist": or_unknown(artist),
        // Chat shows HTML entities as they are.
        "interpolation": { "escapeValue": false },
        "title": or_unknown(title),
        "url": "",
    });
    ask.t("currentSong", options)
}

/// Last.fm sends HTML entities. `None` for a character that does not exist.
fn decode(text: &str) -> Option<String> {
    let text = decode_numbers(text, "&#", 10)?;
    let text = decode_numbers(&text, "&#x", 16)?;
    let names = [("&quot;", "\""), ("&apos;", "'"), ("&lt;", "<"), ("&gt;", ">"), ("&amp;", "&")];
    Some(names.iter().fold(text, |text, (name, character)| text.replace(name, character)))
}

fn decode_numbers(text: &str, open: &str, radix: u32) -> Option<String> {
    let mut output = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(open) {
        output.push_str(before);
        let end = after.find(|c: char| !c.is_digit(radix)).unwrap_or(after.len());
        if end == 0 || !after[end..].starts_with(';') {
            output.push_str(open);
            rest = after;
            continue;
        }
        let code = u32::from_str_radix(&after[..end], radix).ok();
        let code = code.filter(|code| *code <= u32::from(char::MAX))?;
        output.push(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
        rest = &after[end + 1..];
    }
    Some(output + rest)
}

#[cfg(test)]
mod tests {
    use super::super::current::Current;
    use super::super::testing::{english, pro, serve};
    use super::*;
    use crate::roster::Roster;

    struct Stars;

    impl Moderator for Stars {
        async fn moderate(&self, text: &str) -> Option<String> {
            Some(if text.starts_with("Bad") { "***".to_owned() } else { text.to_owned() })
        }
    }

    async fn song(user: &str, key: &str, answer_with: Value) -> (String, Vec<String>) {
        let (i18n, roster) = (english(), Roster::default());
        let ask = Ask {
            i18n: &i18n,
            streamer: &pro(&[("lastFmUsername", json!(user))]),
            current: Current { packet: None, fresh: true, is_dev: false },
            roster: &roster,
            used: "song",
            args: &[],
            multi_account: false,
        };
        let (url, sent) = serve(answer_with).await;
        let text = answer(&ask, &LastFm::new(&url, key).unwrap(), &Stars).await;
        let sent = sent.lock().unwrap().clone();
        (text, sent)
    }

    fn track(artist: &str, title: &str, album: &str, playing: bool) -> Value {
        let mut track = json!({
            "album": { "#text": album }, "artist": { "#text": artist }, "name": title
        });
        if playing {
            track["@attr"] = json!({ "nowplaying": "true" });
        }
        json!({ "recenttracks": { "track": [track] } })
    }

    #[tokio::test]
    async fn decodes_and_moderates_the_song() {
        let answer =
            track("Dr. Dre &amp; Friends", "Everybody&#39;s &#x26; Bad", "The Chronic", true);
        let (text, sent) = song("some user", "key", answer).await;
        assert!(text.contains("Dr. Dre & Friends") && text.contains("Everybody's & Bad"), "{text}");
        assert!(text.contains("[The Chronic]"), "{text}");
        let query = "method=user.getrecenttracks&user=some+user&api_key=key&format=json&limit=1";
        assert!(sent[0].ends_with(query), "{}", sent[0]);

        let (text, _) = song("a", "key", track("Bad Artist", "", "Bad Album", true)).await;
        assert!(
            text.contains("***") && text.contains("Unknown") && text.contains("[***]"),
            "{text}"
        );
        assert!(!text.contains("Bad"), "{text}");
    }

    #[tokio::test]
    async fn explains_why_there_is_no_song() {
        let i18n = english();
        let playing = || track("A", "B", "C", true);
        for (user, key, answer, expected) in [
            ("", "key", playing(), "lastFmNotConfigured"),
            ("a", "", playing(), "songError"),
            ("a", "key", json!({ "error": 6, "message": "User not found" }), "songError"),
            ("a", "key", json!({ "recenttracks": {} }), "songError"),
            ("a", "key", track("A", "&#9999999;", "C", true), "songError"),
            ("a", "key", json!({ "recenttracks": { "track": [] } }), "songNotPlaying"),
            ("a", "key", track("A", "B", "C", false), "songNotPlaying"),
        ] {
            let (text, _) = song(user, key, answer).await;
            assert_eq!(text, i18n.t("en", expected, &Value::Null));
        }
    }
}
