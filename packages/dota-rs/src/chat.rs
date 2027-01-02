//! Writes in chat through the twitch-chat service. Port of `say.ts`, `chat-client.ts`,
//! `reply-sender.ts` and `chat-replies.ts`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::socket_client::SocketClient;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::{sleep, sleep_until, Instant};

use crate::accounts::Who;
use crate::app::{unique_id, App};
use crate::streamer::{Gate, Streamer};

/// Twitch allows 500, and twitch-chat may add two to send the same text twice.
pub const LINE_LIMIT: usize = 500 - 2;

const WHISPER_LIMIT: usize = 10_000;
const WHISPER_EVERY: Duration = Duration::from_millis(1000 / 3);
const WHISPERS_PER_MINUTE: usize = 100;
const MINUTE: Duration = Duration::from_secs(60);

/// The viewer's message that a chat line answers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Asked<'a> {
    /// Shows the first line as a reply to this message.
    pub message_id: Option<&'a str>,
    /// Has twitch-chat drop repeated answers and keep the lines in order.
    pub command_id: Option<&'a str>,
}

impl App {
    /// Writes a line once viewers have seen what it is about, if the streamer wants it.
    pub fn say(self: &Arc<Self>, streamer: &Streamer, gate: Gate<'_>, text: String) {
        if streamer.may_say(gate) {
            self.say_later(streamer, None, text);
        }
    }

    /// Like `say`, for a line that is known to be wanted. `command_id` is the command behind it.
    pub(crate) fn say_later(
        self: &Arc<Self>,
        streamer: &Streamer,
        command_id: Option<&str>,
        text: String,
    ) {
        let (app, token) = (Arc::clone(self), streamer.token.clone());
        let command_id = command_id.map(str::to_owned);
        self.queue.add(streamer.chat_delay(self.config.is_dev), async move {
            // The bot may have been turned off in the meantime.
            if let Some(channel) = app.channels.get(Who::Token(&token)) {
                let asked = Asked { message_id: None, command_id: command_id.as_deref() };
                app.reply(&channel.view().streamer, asked, &[text]);
            }
        });
    }

    /// Like `say`, but without the delay.
    pub fn say_now(&self, streamer: &Streamer, gate: Gate<'_>, text: &str) {
        if streamer.may_say(gate) {
            self.send(streamer, text);
        }
    }

    /// Writes a line now, unless the bot is turned off.
    pub fn send(&self, streamer: &Streamer, text: &str) {
        self.reply(streamer, Asked::default(), &[text]);
    }

    /// Writes a line even while the bot is turned off, to tell that it was.
    pub fn send_always(&self, streamer: &Streamer, text: &str) {
        self.emit_line(streamer, text, Asked::default(), 0);
    }

    /// Answers a viewer. Several lines arrive in order, and only the first one is a reply, so
    /// that the viewer is notified once.
    pub fn reply(&self, streamer: &Streamer, asked: Asked<'_>, lines: &[impl AsRef<str>]) {
        if streamer.is_on("commandDisable") {
            return;
        }
        let batch = (lines.len() > 1 && asked.command_id.is_none())
            .then(|| format!("batch:{}", unique_id()));
        let command_id = asked.command_id.or(batch.as_deref());
        for (index, line) in lines.iter().enumerate() {
            let message_id = asked.message_id.filter(|_| index == 0);
            self.emit_line(streamer, line.as_ref(), Asked { message_id, command_id }, index);
        }
    }

    /// Writes to one viewer. Long texts are split.
    pub fn whisper(&self, twitch_id: &str, text: &str) {
        let text = if text.is_empty() { "Empty whisper message, monka" } else { text };
        // Only fails once the service ends.
        let _ = self.whispers.send((twitch_id.to_owned(), text.to_owned()));
    }

    fn emit_line(&self, streamer: &Streamer, text: &str, asked: Asked<'_>, index: usize) {
        if !streamer.can_chat || streamer.twitch_id.is_empty() {
            return;
        }
        let mut args = vec![json!(streamer.twitch_id), json!(text), json!(asked.message_id)];
        if let Some(command_id) = asked.command_id {
            args.extend([json!(command_id), json!(index)]);
        }
        self.chat.emit("say", args);
    }
}

/// Sends whispers one after another, because Twitch limits them.
pub(crate) async fn send_whispers(
    chat: SocketClient,
    mut waiting: mpsc::UnboundedReceiver<(String, String)>,
) {
    let mut sent = VecDeque::new();
    while let Some((twitch_id, text)) = waiting.recv().await {
        if sent.len() == WHISPERS_PER_MINUTE {
            if let Some(oldest) = sent.pop_front() {
                sleep_until(oldest + MINUTE).await;
            }
        }
        for part in split_whisper(&text) {
            chat.emit("whisper", [Value::from(twitch_id.as_str()), part.into()]);
        }
        sent.push_back(Instant::now());
        sleep(WHISPER_EVERY).await;
    }
}

fn split_whisper(text: &str) -> Vec<String> {
    let characters: Vec<char> = text.chars().collect();
    characters
        .split(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
        .flat_map(|line| line.chunks(WHISPER_LIMIT))
        .map(|part| part.iter().collect())
        .collect()
}

/// Length as Twitch and JavaScript count it.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Adds a hint about another command, if there is room for it.
pub fn with_suggestion(text: String, suggestion: Option<&str>) -> String {
    let Some(suggestion) = suggestion.filter(|suggestion| !suggestion.is_empty()) else {
        return text;
    };
    let suggested = format!("{text} · {suggestion}");
    if length(&suggested) <= LINE_LIMIT {
        suggested
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_out_a_suggestion_that_does_not_fit() {
        let add = |length| with_suggestion("x".repeat(length), Some("Also try !np"));
        assert!(add(483).ends_with(" · Also try !np"));
        assert_eq!(add(484).len(), 484);
        assert_eq!(with_suggestion("Hi".to_owned(), None), "Hi");
    }

    #[test]
    fn splits_whispers_at_line_breaks_and_the_limit() {
        let parts = split_whisper(&format!("a\n\n{}", "b".repeat(10_001)));
        let lengths: Vec<_> = parts.iter().map(String::len).collect();
        assert_eq!(lengths, [1, 10_000, 1]);
    }
}
