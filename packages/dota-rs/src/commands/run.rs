//! Receives chat. Port of `twitch/index.ts`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dotabod_common::database::Database;
use dotabod_common::log;
use serde_json::{json, Value};
use tokio::time::sleep;

use super::alt_accounts::{self, AltAccounts};
use super::gate::{self, Decision, Gate};
use super::rooms::{is_silenced, required_rank, Message, Rooms, SUBSCRIBERS_ONLY, VERIFY_URL};
use super::song::{LastFm, Moderator};
use super::table::{Role, MATCH_COMMANDS};
use crate::accounts::Who;
use crate::app::{App, Lookup};
use crate::channel::{Channel, View};
use crate::chat::{with_suggestion, Asked};
use crate::ranks;

/// The only channel that points out new accounts, and the user who may switch that on.
const ALT_CHECK_CHANNEL: &str = "40754777";
const ALT_CHECK_USER: &str = "32474777";
const RANK_TIMEOUT_SECONDS: u32 = 30;
const CLEAN_EVERY: Duration = Duration::from_secs(5 * 60);
/// Keeps commands that run by themselves within Twitch's limits.
const BETWEEN_COMMANDS: Duration = Duration::from_millis(100);

pub struct Commands<M> {
    pub(super) app: Arc<App>,
    pub(super) moderator: M,
    pub(super) last_fm: LastFm,
    pub(super) rooms: Rooms,
    gate: Mutex<Gate>,
    alt_accounts: Mutex<AltAccounts>,
    checks_alt_accounts: AtomicBool,
}

/// Who sent a command, and where.
#[derive(Clone, Copy)]
pub(super) struct Sender<'a> {
    pub name: &'a str,
    pub id: &'a str,
    pub role: Role,
    /// With a leading `#`.
    pub channel: &'a str,
    pub asked: Asked<'a>,
}

/// Where the answers to one command go.
pub(super) struct Answers<'a> {
    app: &'a App,
    view: &'a View,
    asked: Asked<'a>,
    /// Added to the first answer.
    suggestion: Mutex<Option<String>>,
}

impl Answers<'_> {
    /// Only the first line is a reply to the viewer.
    fn lines(&self, mut lines: Vec<String>) {
        if let Some(first) = lines.first_mut() {
            let suggestion = self.take_suggestion();
            *first = with_suggestion(std::mem::take(first), suggestion.as_deref());
        }
        self.app.reply(&self.view.streamer, self.asked, &lines);
    }

    pub fn say(&self, text: String, reply: bool) {
        let text = with_suggestion(text, self.take_suggestion().as_deref());
        let asked = if reply { self.asked } else { self.unthreaded() };
        self.app.reply(&self.view.streamer, asked, &[text]);
    }

    /// For lines that belong to the command, but do not reply to the viewer.
    pub fn unthreaded(&self) -> Asked<'_> {
        Asked { message_id: None, ..self.asked }
    }

    pub fn take_suggestion(&self) -> Option<String> {
        self.suggestion.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// The names of the bot's own admins. Without an answer there are none, as in Node.
async fn admins(database: &Database) -> Vec<String> {
    let query = [("select", "users(name)"), ("role", "eq.admin")];
    let rows = database.select("admin", &query).await.unwrap_or_default();
    let name = |row: &Value| row["users"]["name"].as_str().map(str::to_owned);
    rows.iter().filter_map(name).filter(|name| !name.is_empty()).collect()
}

impl<M: Moderator + Send + 'static> Commands<M> {
    /// Loads the bot's admins, and frees ended cooldowns from time to time.
    pub async fn start(app: Arc<App>, moderator: M) -> Arc<Self> {
        let admins = admins(&app.database).await;
        let commands = Arc::new(Self {
            last_fm: LastFm::from_env(app.http.clone()),
            app,
            moderator,
            rooms: Rooms::default(),
            gate: Mutex::new(Gate::new(admins)),
            alt_accounts: Mutex::default(),
            checks_alt_accounts: AtomicBool::new(false),
        });
        let running = Arc::downgrade(&commands);
        tokio::spawn(async move {
            loop {
                sleep(CLEAN_EVERY).await;
                let Some(commands) = running.upgrade() else { return };
                commands.gate().clean(Instant::now());
            }
        });
        commands
    }

    /// Handles a `msg` event from twitch-chat. Give each message its own task, so that a slow
    /// command does not hold up the others.
    pub async fn message(self: &Arc<Self>, args: Vec<Value>) {
        if let Some(message) = Message::read(&args) {
            self.handle(&message).await;
        }
    }

    /// Runs the commands that the streamer wants at the start of each match, as the streamer.
    pub async fn run_automatic(&self, channel: &Arc<Channel>) {
        let streamer = channel.view().streamer;
        let setting = "autoCommandsOnMatchStart";
        let wanted = streamer.settings.get(setting, streamer.subscription.as_ref());
        let wanted = wanted.as_array().map(Vec::as_slice).unwrap_or_default();
        let fields = json!({
            "autoCommands": wanted, "hasCommands": !wanted.is_empty(), "token": streamer.token,
        });
        log::info("[AUTO_COMMANDS] Processing auto commands", fields);
        for key in wanted {
            let Some((text, _)) = MATCH_COMMANDS.iter().find(|(_, setting)| key == setting) else {
                let fields = json!({ "commandKey": key, "token": streamer.token });
                log::warn("[AUTO_COMMANDS] Command not found in DelayedCommands", fields);
                continue;
            };
            let fields = json!({ "command": text, "commandKey": key, "token": streamer.token });
            log::info("[AUTO_COMMANDS] Executing auto command", fields);
            let sender = Sender {
                name: &streamer.name,
                id: &streamer.twitch_id,
                role: Role::Broadcaster,
                channel: &format!("#{}", streamer.name.trim_start_matches('#')),
                asked: Asked { message_id: Some(""), command_id: None },
            };
            self.command(channel, sender, text).await;
            let fields = json!({ "command": text, "commandKey": key });
            log::info("[AUTO_COMMANDS] Successfully executed auto command", fields);
            sleep(BETWEEN_COMMANDS).await;
        }
    }

    async fn handle(&self, message: &Message) {
        let Message { channel: name, channel_id, user, text, .. } = message;
        if channel_id.is_empty() {
            log::error("No channelId", json!({ "channel": name, "text": text, "user": user }));
            return;
        }
        let Lookup::Found(channel) = self.app.look_up(Who::TwitchId(channel_id)).await else {
            self.report_missing(message);
            return;
        };
        self.rooms.is_known(name);
        if text == "!altcheck" && (message.user_id == ALT_CHECK_USER || message.is_staff()) {
            self.checks_alt_accounts.fetch_xor(true, Ordering::Relaxed);
            return;
        }
        let view = channel.view();
        if channel_id == ALT_CHECK_CHANNEL && self.checks_alt_accounts.load(Ordering::Relaxed) {
            self.check_alt_account(message, &view).await;
        }
        if !message.is_staff() && self.lacks_rank(message, &view).await {
            return;
        }
        if self.rooms.was_let_in(message) {
            self.close_after(message, &view).await;
            return;
        }
        if text.starts_with('!') && !is_silenced(&view.streamer, text) {
            let sender = Sender {
                name: user,
                id: &message.user_id,
                role: message.role,
                channel: &format!("#{name}"),
                asked: Asked {
                    message_id: Some(&message.message_id),
                    command_id: Some(&message.command_id),
                },
            };
            self.command(&channel, sender, text).await;
        }
    }

    fn report_missing(&self, message: &Message) {
        let Message { channel, channel_id, user, .. } = message;
        if !self.rooms.reports_missing(message, Instant::now()) {
            return;
        }
        let fields = json!({ "channel": channel, "channelId": channel_id, "user": user });
        log::info("[TWITCH] Missing user", fields);
        // Only someone who was loaded before can be written to.
        if let Some(known) = self.app.channels.by_name(channel) {
            let text = self.app.translations().t("en", "missingUser", &Value::Null);
            self.app.send(&known.view().streamer, &text);
        }
    }

    /// Lets nobody else in after the one viewer that `!pleb` was for.
    async fn close_after(&self, message: &Message, view: &View) {
        let Message { channel, channel_id, user, .. } = message;
        let closed = self.app.twitch.update_chat_settings(channel_id, SUBSCRIBERS_ONLY).await;
        if let Err(error) = closed {
            let fields = json!({ "channel": channel, "error": error.to_string() });
            log::error("[TWITCH] Failed to turn subscriber mode on again", fields);
            return;
        }
        let options = json!({ "context": "off", "emote": "EZ Clap", "name": user });
        let text = self.app.translations().t("en", "pleb", &options);
        self.app.send(&view.streamer, &text);
    }

    async fn check_alt_account(&self, message: &Message, view: &View) {
        let Message { channel, channel_id, user, user_id, .. } = message;
        let known = self.alt_accounts().should_warn(user, Instant::now());
        let warn = match known {
            Some(warn) => warn,
            None => {
                let twitch = &self.app.twitch;
                let found = alt_accounts::check(twitch, channel, channel_id, (user_id, user)).await;
                self.alt_accounts().remember(user, found, Instant::now());
                found
            }
        };
        if warn {
            let options = json!({ "emote": "hesRight", "emote2": "PepeMods", "name": user });
            let text = self.app.t(&view.streamer, "altAccount", options);
            let asked = Asked { message_id: Some(&message.message_id), command_id: None };
            self.app.reply(&view.streamer, asked, &[text]);
        }
    }

    /// Times out viewers below the rank that the channel requires.
    async fn lacks_rank(&self, message: &Message, view: &View) -> bool {
        let Some((required, name)) = required_rank(&view.streamer) else { return false };
        let Message { channel, channel_id, user, user_id, .. } = message;
        let tier = self.app.rank_profile(user).await.map_or(0, |profile| profile.tier);
        if f64::from(tier) >= required {
            return false;
        }
        let required = name.unwrap_or_else(|| ranks::title(required as u32));
        let mut options = json!({ "name": user, "requiredRank": required, "url": VERIFY_URL });
        let reason = self.app.t(&view.streamer, "rankOnlyMode", options.clone());
        let seconds = Some(RANK_TIMEOUT_SECONDS);
        if let Err(error) = self.app.twitch.ban(channel_id, user_id, seconds, &reason).await {
            let fields = json!({
                "channel": channel, "error": error.to_string(), "messageId": message.message_id,
                "user": user,
            });
            log::error("[TWITCH] Failed to delete message or timeout user", fields);
        }
        if self.rooms.explains_rank(channel, Instant::now()) {
            options["userRank"] = ranks::title(tier).into();
            self.app.send(&view.streamer, &self.app.t(&view.streamer, "rankOnlyMode", options));
        }
        true
    }

    async fn command(&self, channel: &Arc<Channel>, sender: Sender<'_>, text: &str) {
        let view = channel.view();
        let (streamer, i18n) = (&view.streamer, self.app.translations());
        let place = gate::Channel { id: &streamer.twitch_id, streamer, live: view.online };
        let user = (sender.name, sender.role);
        let decision = self.gate().decide(&i18n, &place, user, text, Instant::now());
        let answers = |suggestion| Answers {
            app: &self.app,
            view: &view,
            asked: sender.asked,
            suggestion: Mutex::new(suggestion),
        };
        match decision {
            Decision::Ignore => {}
            Decision::Reply(text) => answers(None).say(text, true),
            Decision::Run(mut run) => {
                let answers = answers(run.suggestion.take());
                match self.run(channel, &view, sender, &run, &answers).await {
                    Ok(lines) => answers.lines(lines),
                    Err(error) => {
                        let fields = json!({
                            "channel": sender.channel, "command": run.command.name,
                            "error": error.to_string(),
                        });
                        log::error("[COMMAND] Handler threw", fields);
                    }
                }
            }
        }
    }

    pub(super) fn is_moderator(&self, sender: Sender<'_>) -> bool {
        self.gate().may(sender.name, sender.role, Role::Moderator)
    }

    fn gate(&self) -> MutexGuard<'_, Gate> {
        self.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn alt_accounts(&self) -> MutexGuard<'_, AltAccounts> {
        self.alt_accounts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
