//! Translates in-game chat. Port of `prepare-chat-message.ts`, `translate-chat-message.ts`,
//! `dota-chat-lingo.ts` and `translation-message-format.ts`.
//!
//! For each chat event call `Translator::prepare`. Collect the lines that it returns, and later
//! pass them to `merge_lines` and `Translator::translate`.
//!
//! `data/translation.txt` holds the word lists of those files and the language data of `franc`. A
//! Vitest test there keeps the file in step, and checks the same example messages as the test here.

use std::env;
use std::hash::{BuildHasher, RandomState};
use std::time::Duration;

use dotabod_common::i18n::I18n;
use dotabod_common::log;
use futures_util::future::join_all;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tokio::time::{sleep_until, Instant};

use crate::chat_text;
use crate::commands::parse::is_space;
use crate::heroes::name_or_color;
use crate::profanity::{Moderator, REDACTED};
use crate::roster::Player;
use crate::streamer::Streamer;
use crate::words::section;

mod language;
mod lingo;

const DATA: &str = include_str!("../../data/translation.txt");
/// DeepL reads this for the sense of words, and neither translates nor charges for it. Keep it to
/// plain content: instructions made DeepL invent text such as "gg" and "push mid".
const CONTEXT: &str = "Dota 2 match chat. Roshan, Black King Bar (BKB), Smoke of Deceit, Observer Ward, courier, buyback, mid lane, gank, carry, support.";
/// The library whose requests these are.
const CLIENT: &str = "deepl-node/1.27.0";
const RECENT_MESSAGES: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(5);
const ATTEMPTS: u32 = 5;
/// Between the parts of one chat message.
pub const SEPARATOR: &str = " | ";

/// Where translations go. At least one of `in_chat` and `on_overlay` is set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub language: &'static str,
    pub in_chat: bool,
    pub on_overlay: bool,
}

impl Target {
    /// `None` if the streamer has translations off, or DeepL does not know their language.
    pub fn of(streamer: &Streamer) -> Option<Self> {
        let in_chat = streamer.is_on("autoTranslate");
        let on_overlay = streamer.is_on("translateOnOverlay");
        if !in_chat && !on_overlay {
            return None;
        }
        let setting = streamer.settings.get("translationLanguage", streamer.subscription.as_ref());
        // Not every language in the settings is one that DeepL knows.
        let mut languages = section(DATA, "targets").lines().filter_map(|l| l.split_once('\t'));
        let (_, language) = languages.find(|(name, _)| setting == *name)?;
        Some(Self { language, in_chat, on_overlay })
    }
}

/// What one player wrote, with the messages before it, oldest first.
#[derive(Debug, PartialEq)]
pub struct Message {
    pub player_id: i64,
    pub text: String,
    pub recent: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub struct Translation {
    pub player_id: i64,
    pub text: String,
}

/// Joins the lines of each player, because players split one sentence over several lines. The
/// texts of the result are what later batches need as `earlier`.
pub fn merge_lines(lines: &[(i64, String)], earlier: &[String]) -> Vec<Message> {
    let mut messages: Vec<(i64, String)> = Vec::new();
    for (player_id, line) in lines {
        match messages.iter_mut().find(|(id, _)| id == player_id) {
            Some((_, text)) => *text = format!("{text} {line}"),
            None => messages.push((*player_id, line.clone())),
        }
    }
    let mut history = earlier.to_vec();
    let with_history = messages.into_iter().map(|(player_id, text)| {
        let recent = history[history.len().saturating_sub(RECENT_MESSAGES)..].to_vec();
        history.push(text.clone());
        Message { player_id, text, recent }
    });
    with_history.collect()
}

pub struct Translator {
    http: Client,
    url: String,
    key: String,
}

impl Translator {
    pub fn new(http: Client, url: &str, key: &str) -> Self {
        Self { http, url: url.trim_end_matches('/').to_owned(), key: key.to_owned() }
    }

    /// Reads `DEEPL_KEY` and `DEEPL_URL`. `None` without a key: nothing is translated then.
    pub fn from_env(http: Client) -> Option<Self> {
        let read = |name| env::var(name).ok().filter(|value: &String| !value.is_empty());
        let key = read("DEEPL_KEY")?;
        // Keys of free accounts end like this.
        let host = if key.ends_with(":fx") { "api-free" } else { "api" };
        let url = read("DEEPL_URL").unwrap_or_else(|| format!("https://{host}.deepl.com"));
        Some(Self::new(http, &url, &key))
    }

    /// The moderated text of a chat event and where its translation goes. `None` if it is not
    /// translated.
    pub async fn prepare(
        &self,
        streamer: &Streamer,
        text: &str,
        moderator: &Moderator,
    ) -> Option<(String, Target)> {
        // Moderation may ask OpenAI, so check first that the text is needed.
        let target = Target::of(streamer)?;
        let text = moderator.moderate(text.trim_matches(is_space)).await;
        (!text.is_empty() && text != REDACTED).then_some((text, target))
    }

    /// Translates the messages that need it, and moderates the result. Failures are logged and
    /// left out. `hero_names` are the heroes in this match.
    pub async fn translate(
        &self,
        messages: &[Message],
        hero_names: &[&str],
        target: Target,
        moderator: &Moderator,
    ) -> Vec<Translation> {
        let one = |message| async move {
            match self.translate_one(message, hero_names, target.language).await {
                Ok(text) => Some(Translation {
                    player_id: message.player_id,
                    text: moderator.moderate(&text?).await,
                }),
                Err(error) => {
                    log::error(
                        "[Translate] Error:",
                        json!({ "error": error, "message": message.text }),
                    );
                    None
                }
            }
        };
        join_all(messages.iter().map(one)).await.into_iter().flatten().collect()
    }

    async fn translate_one(
        &self,
        message: &Message,
        hero_names: &[&str],
        language: &str,
    ) -> Result<Option<String>, String> {
        let Some(request) = lingo::request(&message.text, language) else {
            return Ok(None);
        };
        let mut context = vec![CONTEXT.to_owned()];
        if !hero_names.is_empty() {
            context.push(format!("Heroes in this match: {}.", hero_names.join(", ")));
        }
        context.extend_from_slice(&message.recent);
        let text = self.ask(&request, language, &context.join("\n")).await?;
        // Leave out what only differs in case and punctuation.
        let words = lingo::words(&text);
        let is_new = !words.is_empty() && words != lingo::words(&message.text);
        Ok(is_new.then_some(text))
    }

    /// Tries again after a while if DeepL is busy or cannot be reached. The waits are those of its
    /// Node library.
    async fn ask(
        &self,
        request: &lingo::Request,
        language: &str,
        context: &str,
    ) -> Result<String, String> {
        // In a block, because a task that still holds the serializer cannot change threads.
        let body = {
            let mut body = form_urlencoded::Serializer::new(String::new());
            body.append_pair("target_lang", language);
            if let Some(source) = request.source {
                body.append_pair("source_lang", source);
            }
            body.append_pair("show_billed_characters", "1");
            body.append_pair("text", &request.text).append_pair("context", context);
            body.finish()
        };

        let mut wait = Duration::from_secs(1);
        let mut retry_at = Instant::now() + wait;
        let mut attempt = 1;
        loop {
            let left = retry_at.saturating_duration_since(Instant::now());
            let answer = self.send(body.clone(), TIMEOUT.max(left)).await;
            let is_temporary = match &answer {
                Ok((status, _)) => {
                    *status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
                }
                Err(_) => true,
            };
            if !is_temporary || attempt == ATTEMPTS {
                let (status, body) = answer
                    .map_err(|error| format!("Connection failure: {}", error.without_url()))?;
                return read_answer(status, &body);
            }
            sleep_until(retry_at).await;
            wait = wait.mul_f64(1.6);
            retry_at = Instant::now() + wait.mul_f64(jitter());
            attempt += 1;
        }
    }

    async fn send(
        &self,
        body: String,
        timeout: Duration,
    ) -> Result<(StatusCode, String), reqwest::Error> {
        let request = self
            .http
            .post(format!("{}/v2/translate", self.url))
            .header(AUTHORIZATION, format!("DeepL-Auth-Key {}", self.key))
            .header(USER_AGENT, CLIENT)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded;charset=utf-8")
            .timeout(timeout)
            .body(body);
        let response = request.send().await?;
        Ok((response.status(), response.text().await?))
    }
}

/// Between 0.77 and 1.23, so that messages that failed together are not sent together again.
fn jitter() -> f64 {
    let random = RandomState::new().hash_one(()) as f64 / u64::MAX as f64;
    0.77 + 0.46 * random
}

fn read_answer(status: StatusCode, body: &str) -> Result<String, String> {
    let body: Value = serde_json::from_str(body).unwrap_or_default();
    if status.is_success() || status.is_redirection() {
        let text = body["translations"][0]["text"].as_str();
        return text.map(str::to_owned).ok_or_else(|| "Error parsing response JSON".to_owned());
    }
    let reason = match status.as_u16() {
        400 => "Bad request".to_owned(),
        403 => "Authorization failure, check auth_key".to_owned(),
        404 => "Not found".to_owned(),
        429 => "Too many requests, DeepL servers are currently experiencing high load".to_owned(),
        456 => "Quota for this billing period has been exceeded".to_owned(),
        503 => "Service unavailable".to_owned(),
        _ => format!("Unexpected status code: {status}"),
    };
    let detail = |name: &str| body[name].as_str().map(|text| format!(", {name}: {text}"));
    let details = [detail("message"), detail("detail")].into_iter().flatten();
    Err(details.fold(reason, |reason, detail| reason + &detail))
}

/// The hero or color of a player, or a neutral label. Never shows the player ID: it starts at 0
/// and is shuffled in high-MMR games, so viewers would take it for another player.
pub fn speaker_label(
    i18n: &I18n,
    streamer: &Streamer,
    players: &[Player],
    player_id: i64,
) -> String {
    let id = usize::try_from(player_id).ok();
    let listed = players.iter().position(|player| player.slot.is_some() && player.slot == id);
    // For the same reason a guess by position is wrong in high-MMR games.
    let index = listed.or(id.filter(|_| !streamer.is_high_mmr()));
    index
        .and_then(|index| {
            let hero_id = players.get(index).and_then(|player| player.hero_id);
            name_or_color(hero_id.unwrap_or_default(), Some(index))
        })
        .map_or_else(
            || i18n.t(&streamer.locale, "chatTranslation.unknownPlayer", &Value::Null),
            str::to_owned,
        )
}

/// The chat messages for the overlay text, which is `label: translation` joined by `SEPARATOR`.
pub fn chat_lines(i18n: &I18n, locale: &str, text: &str) -> Vec<String> {
    let parts: Vec<_> = text.split(SEPARATOR).map(str::to_owned).collect();
    chat_text::split(&parts, SEPARATOR, |text| {
        i18n.t(locale, "chatTranslation.message", &json!({ "message": text }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::testing::{english, pro};
    use crate::fake_api::FakeApi;

    fn message(text: &str, recent: &[&str]) -> Message {
        let recent = recent.iter().map(|text| (*text).to_owned()).collect();
        Message { player_id: 1, text: text.to_owned(), recent }
    }

    fn answer(text: &str) -> (u16, Value) {
        (200, json!({ "translations": [{ "detected_source_language": "RU", "text": text }] }))
    }

    async fn translate(api: &FakeApi, messages: &[Message], heroes: &[&str]) -> Vec<Translation> {
        let target = Target { language: "en-US", in_chat: true, on_overlay: false };
        let moderator = Moderator::new(Client::new(), "", "");
        let translator = Translator::new(Client::new(), &api.url, "key:fx");
        translator.translate(messages, heroes, target, &moderator).await
    }

    fn one(text: &str) -> Vec<Translation> {
        vec![Translation { player_id: 1, text: text.to_owned() }]
    }

    #[tokio::test]
    async fn sends_the_request_of_the_node_library() {
        let api = FakeApi::start([answer("The courier died")]).await;
        let message = message("кура сдохла", &["где кура?", "gg & wp"]);
        assert_eq!(translate(&api, &[message], &["Pudge", "Lina"]).await, one("The courier died"));
        let request = &api.requests()[0];
        assert_eq!(request.path, "/v2/translate");
        assert_eq!(request.headers["authorization"], "DeepL-Auth-Key key:fx");
        assert_eq!(
            request.headers["content-type"],
            "application/x-www-form-urlencoded;charset=utf-8"
        );
        let fields: Vec<_> = form_urlencoded::parse(request.body.as_bytes()).into_owned().collect();
        let context = format!("{CONTEXT}\nHeroes in this match: Pudge, Lina.\nгде кура?\ngg & wp");
        let expected = [
            ("target_lang", "en-US"),
            ("source_lang", "ru"),
            ("show_billed_characters", "1"),
            ("text", "курьер сдохла"),
            ("context", &context),
        ];
        assert_eq!(fields, expected.map(|(name, value)| (name.to_owned(), value.to_owned())));
    }

    #[tokio::test]
    async fn tries_again_when_deepl_is_busy() {
        let api = FakeApi::start([(429, json!({})), answer("Go mid")]).await;
        assert_eq!(translate(&api, &[message("го мид", &[])], &[]).await, one("Go mid"));
        assert_eq!(api.requests().len(), 2);
    }

    #[tokio::test]
    async fn leaves_out_failures_and_translations_that_say_nothing_new() {
        let api = FakeApi::start([(456, json!({ "message": "Quota exceeded" }))]).await;
        assert_eq!(translate(&api, &[message("го мид", &[])], &[]).await, []);
        assert_eq!(api.requests().len(), 1);
        let api = FakeApi::start([answer("Bitte, Wards kaufen!")]).await;
        assert_eq!(translate(&api, &[message("bitte wards kaufen", &[])], &[]).await, []);
        assert_eq!(translate(&api, &[message("gg wp", &[])], &[]).await, []);
        assert_eq!(api.requests().len(), 1);
    }

    #[tokio::test]
    async fn moderates_translations() {
        let api = FakeApi::start([answer("he is a minor")]).await;
        assert_eq!(translate(&api, &[message("го мид", &[])], &[]).await, one(REDACTED));
    }

    #[test]
    fn explains_refusals() {
        let status = |code| StatusCode::from_u16(code).unwrap();
        let read = |code, body| read_answer(status(code), body).unwrap_err();
        assert_eq!(
            read(456, r#"{"message":"Quota exceeded"}"#),
            "Quota for this billing period has been exceeded, message: Quota exceeded"
        );
        assert_eq!(read(200, "<html>"), "Error parsing response JSON");
        assert_eq!(read(500, ""), "Unexpected status code: 500 Internal Server Error");
    }

    #[tokio::test]
    async fn moderates_only_messages_that_are_translated() {
        let api = FakeApi::start([(200, json!({ "results": [{ "flagged": false }] }))]).await;
        let moderator = Moderator::new(Client::new(), &api.url, "key");
        let translator = Translator::new(Client::new(), "", "key");
        let prepare = async |settings: &[(&str, Value)], text| {
            translator.prepare(&pro(settings), text, &moderator).await
        };
        let on = ("translateOnOverlay", json!(true));
        let thai = ("translationLanguage", json!("th-TH"));
        assert_eq!(prepare(&[], "идём мид").await, None);
        assert_eq!(prepare(&[on.clone(), thai], "идём мид").await, None);
        assert_eq!(api.requests().len(), 0);

        let portuguese = ("translationLanguage", json!("pt-BR"));
        let target = Target { language: "pt-BR", in_chat: false, on_overlay: true };
        let prepared = prepare(&[on.clone(), portuguese], "  идём мид ").await;
        assert_eq!(prepared, Some(("идём мид".to_owned(), target)));
        assert_eq!(api.requests().len(), 1);
        assert_eq!(prepare(std::slice::from_ref(&on), "i am 12").await, None);
        assert_eq!(prepare(&[on], " ").await, None);

        let free = Streamer { subscription: None, ..pro(&[("autoTranslate", json!(true))]) };
        assert_eq!(Target::of(&free), None);
    }

    #[test]
    fn joins_the_lines_of_each_player() {
        let lines = [(1, "приду"), (2, "где"), (1, "в бот")];
        let lines = lines.map(|(player_id, text)| (player_id, text.to_owned()));
        let earlier = ["a", "b", "c", "d", "e", "f"].map(str::to_owned);
        let second = message("где", &["c", "d", "e", "f", "приду в бот"]);
        assert_eq!(
            merge_lines(&lines, &earlier),
            [
                message("приду в бот", &["b", "c", "d", "e", "f"]),
                Message { player_id: 2, ..second }
            ]
        );
    }

    #[test]
    fn names_speakers_without_their_number() {
        let player = |slot, hero_id| Player {
            slot: Some(slot),
            hero_id: Some(hero_id),
            ..Player::default()
        };
        let players = [player(7, 1), player(1, 26)];
        let mut streamer = pro(&[]);
        let label = |streamer: &Streamer, id| speaker_label(&english(), streamer, &players, id);
        assert_eq!(label(&streamer, 7), "Anti-Mage");
        assert_eq!(label(&streamer, 8), "Green");
        assert_eq!(label(&streamer, 10), "a player");
        assert_eq!(label(&streamer, -1), "a player");
        streamer.mmr = 9000.0;
        assert_eq!(label(&streamer, 1), "Lion");
        assert_eq!(label(&streamer, 8), "a player");
    }

    #[test]
    fn splits_long_translations_between_speakers() {
        let parts = [format!("Lion: {}", "a".repeat(300)), format!("Axe: {}", "b".repeat(300))];
        let lines = chat_lines(&english(), "en", &parts.join(SEPARATOR));
        let expected = parts.map(|part| format!("{part} (translation of in-game chat)"));
        assert_eq!(lines, expected);
    }
}
