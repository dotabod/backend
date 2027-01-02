//! Which replies are sent, and in which order. Port of the queue in `socket-chat.ts` and the
//! duplicate check in `handle-chat.ts`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use serde_json::json;

use crate::recent::Recent;
use crate::{delivery, fit, lock, Chat};

pub const REMEMBER: Duration = Duration::from_secs(5);

/// Two replies are the same if these are.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Key {
    pub channel: String,
    /// The chat message this answers.
    pub command: Option<String>,
    /// The position among the messages that answer it.
    pub part: u32,
    /// The chat message this is shown as a reply to.
    pub parent: Option<String>,
    /// What viewers see.
    pub message: String,
}

pub struct Reply {
    pub key: Key,
    /// Before it was made to fit.
    pub text: String,
    /// Whether to turn the bot off if the channel does not let it speak.
    pub may_disable: bool,
}

impl Reply {
    pub fn new(
        channel: String,
        text: String,
        parent: Option<String>,
        command: Option<String>,
        part: u32,
    ) -> Self {
        let command = command.filter(|id| !id.is_empty());
        let part = if command.is_some() { part } else { 0 };
        let parent = parent.filter(|id| !id.is_empty());
        let message = fit::fit(&text).into_owned();
        Self { key: Key { channel, command, part, parent, message }, text, may_disable: true }
    }
}

type Command = (String, String);

pub struct Replies {
    /// The next answers to each command. A queue exists while one of its answers is on its way.
    queues: HashMap<Command, VecDeque<Reply>>,
    in_flight: HashSet<Key>,
    sent: Recent<Key>,
}

impl Replies {
    pub fn new(remember: Duration) -> Self {
        Self { queues: HashMap::new(), in_flight: HashSet::new(), sent: Recent::new(remember) }
    }

    /// Returns why the reply is not needed, or remembers that it is on its way.
    fn accept(&mut self, key: &Key) -> Result<(), &'static str> {
        // Equal announcements can be about different events.
        if key.command.is_none() && key.parent.is_none() {
            return Ok(());
        }
        if self.sent.contains(key) {
            return Err("reply_already_sent");
        }
        if self.in_flight.insert(key.clone()) {
            Ok(())
        } else {
            Err("reply_in_flight")
        }
    }

    fn finish(&mut self, key: Key, was_sent: bool) {
        if self.in_flight.remove(&key) && was_sent {
            self.sent.insert(key);
        }
    }

    fn next(&mut self, command: &Command) -> Option<Reply> {
        let next = self.queues.get_mut(command)?.pop_front();
        if next.is_none() {
            self.queues.remove(command);
        }
        next
    }

    pub fn expire(&mut self) {
        self.sent.expire();
    }
}

impl Chat {
    /// Sends a reply after the earlier ones to the same command. Call this in the order of
    /// arrival. A repeated one is dropped now, because it would look new after a failure.
    pub(crate) fn say(self: &Arc<Self>, reply: Reply) {
        let mut replies = lock(&self.replies);
        if let Err(reason) = replies.accept(&reply.key) {
            log::info(delivery::SKIPPED, json!({ "reason": reason }));
            return;
        }
        let chat = Arc::clone(self);
        let Some(command) = reply.key.command.clone() else {
            tokio::spawn(async move { chat.finish(reply).await });
            return;
        };
        let command = (reply.key.channel.clone(), command);
        if let Some(queue) = replies.queues.get_mut(&command) {
            queue.push_back(reply);
            return;
        }
        replies.queues.insert(command.clone(), VecDeque::from([reply]));
        tokio::spawn(async move {
            while let Some(reply) = chat.next_reply(&command) {
                chat.finish(reply).await;
            }
        });
    }

    fn next_reply(&self, command: &Command) -> Option<Reply> {
        lock(&self.replies).next(command)
    }

    async fn finish(&self, reply: Reply) {
        let was_sent = self.deliver(&reply).await;
        lock(&self.replies).finish(reply.key, was_sent);
    }
}
