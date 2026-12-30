//! Translates in-game chat. Port of `prepare-chat-message.ts`, `translate-chat-message.ts`,
//! `dota-chat-lingo.ts` and `translation-message-format.ts`.
//!
//! For each chat event call `Translator::prepare`. Collect the lines that it returns, and later
//! pass them to `merge_lines` and `Translator::translate`.

use std::env;

use dotabod_common::i18n::I18n;
use dotabod_common::log;
use futures_util::future::join_all;
use reqwest::Client;
use serde_json::{json, Value};

use crate::chat_text;
use crate::commands::parse::is_space;
use crate::heroes::name_or_color;
use crate::profanity::{Moderator, REDACTED};
use crate::roster::Player;
use crate::streamer::Streamer;

const RECENT_MESSAGES: usize = 5;
/// Between the parts of one chat message.
pub const SEPARATOR: &str = " | ";

/// The language DeepL translates into for each language in the settings.
const LANGUAGES: [(&str, &str); 25] = [
    ("cs-CZ", "cs"),
    ("da-DK", "da"),
    ("de-DE", "de"),
    ("el-GR", "el"),
    ("en", "en-US"),
    ("en-US", "en-US"),
    ("es-ES", "es"),
    ("fi-FI", "fi"),
    ("fr-FR", "fr"),
    ("hu-HU", "hu"),
    ("it-IT", "it"),
    ("ja-JP", "ja"),
    ("ko-KR", "ko"),
    ("nl-NL", "nl"),
    ("no-NO", "nb"),
    ("pl-PL", "pl"),
    ("pt-BR", "pt-BR"),
    ("pt-PT", "pt-PT"),
    ("ro-RO", "ro"),
    ("ru-RU", "ru"),
    ("sv-SE", "sv"),
    ("tr-TR", "tr"),
    ("uk-UA", "uk"),
    ("zh-CN", "zh"),
    ("zh-TW", "zh"),
];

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
        let (_, language) = LANGUAGES.iter().find(|(name, _)| setting == *name)?;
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
        let _ = (&self.http, &self.url, &self.key);
        todo!("translate {message:?} into {language} with {hero_names:?}")
    }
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
