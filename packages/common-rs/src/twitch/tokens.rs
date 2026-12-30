//! The app token, the tokens of streamers and whether the bot is banned.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::Instant;

use super::request::{receive, As};
use super::{Error, Twitch};
use crate::{log, time};

const APP_TOKEN_AGE: Duration = Duration::from_secs(3600);
const BOT_CHECK_EVERY: Duration = Duration::from_secs(60);
/// Tokens are replaced a little before they expire.
const EARLY: SignedDuration = SignedDuration::from_secs(60);

#[derive(Default)]
pub(super) struct Tokens {
    app: AsyncMutex<Option<AppToken>>,
    bot: Mutex<BotStatus>,
    users: Mutex<HashMap<String, Arc<AsyncMutex<Slot>>>>,
}

struct AppToken {
    access: Arc<str>,
    fetched: Instant,
}

#[derive(Default)]
struct BotStatus {
    banned: bool,
    checked: Option<Instant>,
}

/// Locked while its tokens are loaded or refreshed, so that happens once at a time per user.
#[derive(Default)]
enum Slot {
    #[default]
    Empty,
    Ready(UserTokens),
    /// The last refresh failed.
    Failed,
}

struct UserTokens {
    access: Arc<str>,
    refresh: String,
    /// `None` if Twitch did not say.
    expires: Option<Timestamp>,
    /// Separated by spaces.
    scopes: Box<str>,
}

impl UserTokens {
    fn check(&self, scope: Option<&'static str>) -> Result<(), Error> {
        let grants = |granted: &str, wanted: &str| {
            // The old name of the same scope.
            granted == wanted
                || (granted == "user:edit:broadcast" && wanted == "channel:manage:broadcast")
        };
        match scope {
            Some(wanted) if !self.scopes.split(' ').any(|granted| grants(granted, wanted)) => {
                Err(Error::MissingScope(wanted))
            }
            _ => Ok(()),
        }
    }

    fn is_expired(&self) -> bool {
        self.expires.is_some_and(|at| Timestamp::now() > at)
    }
}

fn expiry(obtained: Timestamp, seconds: i64) -> Timestamp {
    obtained.saturating_add(SignedDuration::from_secs(seconds) - EARLY).unwrap_or(obtained)
}

/// What the token endpoint answers.
#[derive(Deserialize)]
struct Granted {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    #[serde(default)]
    scope: Vec<String>,
}

impl Twitch {
    /// Makes sure an app token is ready. Requests fetch it by themselves, so this is only for
    /// callers that want to tell a failed token apart from a failed request.
    pub async fn prepare_app_token(&self) -> Result<(), Error> {
        self.app_token().await.map(drop)
    }

    /// Replaces the app token, for callers that see a status 401 in an `Answer`. All other
    /// requests do this by themselves.
    pub async fn renew_app_token(&self) -> Result<(), Error> {
        let mut app = self.tokens.app.lock().await;
        self.fetch_app_token(&mut app).await.map(drop)
    }

    /// Loads the user's tokens from the database again, such as after a new sign-in. Keeps the
    /// ones in memory if that fails. Also ends `Error::SignInRequired`.
    pub async fn reload(&self, user_id: &str) -> Result<(), Error> {
        let slot = self.slot(user_id);
        let mut slot = slot.lock().await;
        *slot = Slot::Ready(self.load(user_id).await?);
        Ok(())
    }

    /// Drops the user's tokens from memory. The next request loads them again.
    pub fn forget(&self, user_id: &str) {
        self.tokens.users.lock().unwrap_or_else(PoisonError::into_inner).remove(user_id);
    }

    /// Whether the bot's own account can be used. Asks the database at most once a minute and
    /// counts no answer as banned.
    pub async fn bot_is_banned(&self) -> bool {
        {
            let mut bot = self.tokens.bot.lock().unwrap_or_else(PoisonError::into_inner);
            if bot.checked.is_some_and(|at| at.elapsed() < BOT_CHECK_EVERY) {
                return bot.banned;
            }
            bot.checked = Some(Instant::now());
        }
        let row = self.account(self.bot_id(), "requires_refresh").await;
        let banned = row.is_none_or(|row| row["requires_refresh"] == true);
        if banned {
            log::info("[TWITCH] Bot is banned, tokens are invalid", json!({}));
        }
        self.set_bot_banned(banned);
        banned
    }

    /// Overrides the answer of `bot_is_banned` until the next look at the database.
    pub fn set_bot_banned(&self, banned: bool) {
        self.tokens.bot.lock().unwrap_or_else(PoisonError::into_inner).banned = banned;
    }

    pub(super) async fn token(&self, who: As<'_>) -> Result<Arc<str>, Error> {
        match who {
            As::App => self.app_token().await,
            As::User { id, scope } => self.user_token(id, scope, None).await,
        }
    }

    /// Replaces a token that Twitch rejected, unless another request already did.
    pub(super) async fn renew(&self, who: As<'_>, rejected: &str) -> Result<Arc<str>, Error> {
        match who {
            As::App => {
                let mut app = self.tokens.app.lock().await;
                match &*app {
                    Some(app) if *app.access != *rejected => Ok(Arc::clone(&app.access)),
                    _ => self.fetch_app_token(&mut app).await,
                }
            }
            As::User { id, scope } => self.user_token(id, scope, Some(rejected)).await,
        }
    }

    pub(super) async fn app_token(&self) -> Result<Arc<str>, Error> {
        let mut app = self.tokens.app.lock().await;
        match &*app {
            Some(app) if app.fetched.elapsed() < APP_TOKEN_AGE => Ok(Arc::clone(&app.access)),
            _ => self.fetch_app_token(&mut app).await,
        }
    }

    async fn fetch_app_token(&self, app: &mut Option<AppToken>) -> Result<Arc<str>, Error> {
        let granted = self.grant(&[("grant_type", "client_credentials")]).await?;
        let access: Arc<str> = granted.access_token.into();
        *app = Some(AppToken { access: Arc::clone(&access), fetched: Instant::now() });
        Ok(access)
    }

    async fn user_token(
        &self,
        id: &str,
        scope: Option<&'static str>,
        rejected: Option<&str>,
    ) -> Result<Arc<str>, Error> {
        let slot = self.slot(id);
        let mut slot = slot.lock().await;
        if matches!(*slot, Slot::Empty) {
            *slot = Slot::Ready(self.load(id).await?);
        }
        let Slot::Ready(tokens) = &mut *slot else { return Err(Error::SignInRequired) };
        tokens.check(scope)?;
        if tokens.is_expired() || rejected == Some(&*tokens.access) {
            match self.refresh(id, &tokens.refresh).await {
                Ok(fresh) => *tokens = fresh,
                Err(error) => {
                    *slot = Slot::Failed;
                    return Err(error);
                }
            }
            tokens.check(scope)?;
        }
        Ok(Arc::clone(&tokens.access))
    }

    fn slot(&self, user_id: &str) -> Arc<AsyncMutex<Slot>> {
        let mut users = self.tokens.users.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = users.get(user_id) {
            return Arc::clone(slot);
        }
        Arc::clone(users.entry(user_id.to_owned()).or_default())
    }

    async fn load(&self, user_id: &str) -> Result<UserTokens, Error> {
        const COLUMNS: &str = "access_token,refresh_token,expires_in,scope,obtainment_timestamp";
        let row = self.account(user_id, COLUMNS).await.ok_or(Error::NoTokens)?;
        let text = |key: &str| row[key].as_str().filter(|text| !text.is_empty());
        let (Some(access), Some(refresh)) = (text("access_token"), text("refresh_token")) else {
            log::info("[TWITCH] Missing tokens", json!({ "lookupTwitchId": user_id }));
            return Err(Error::NoTokens);
        };
        // Rows written by the dashboard sign-in have no obtainment_timestamp.
        let obtained = text("obtainment_timestamp").and_then(time::parse);
        let obtained = obtained.unwrap_or_else(Timestamp::now);
        Ok(UserTokens {
            access: access.into(),
            refresh: refresh.to_owned(),
            expires: Some(expiry(obtained, row["expires_in"].as_i64().unwrap_or_default())),
            scopes: text("scope").unwrap_or_default().into(),
        })
    }

    async fn account(&self, user_id: &str, columns: &str) -> Option<Value> {
        let user = format!("eq.{user_id}");
        let query =
            [("select", columns), ("providerAccountId", user.as_str()), ("provider", "eq.twitch")];
        let problem = match self.database.select("accounts", &query).await {
            Ok(mut rows) if !rows.is_empty() => return Some(rows.swap_remove(0)),
            Ok(_) => "no account".to_owned(),
            Err(error) => error.to_string(),
        };
        log::error(
            "[TWITCH] Error fetching tokens",
            json!({ "error": problem, "twitchId": user_id }),
        );
        None
    }

    async fn refresh(&self, user_id: &str, refresh: &str) -> Result<UserTokens, Error> {
        let query = [("grant_type", "refresh_token"), ("refresh_token", refresh)];
        let granted = match self.grant(&query).await {
            Ok(granted) => granted,
            // Any failure counts, as in Node. That includes an outage, although the token may
            // still work afterwards.
            Err(error) => {
                log::error("[TWITCH] Failed to refresh tokens", json!({ "twitchId": user_id }));
                self.save(user_id, json!({ "requires_refresh": true }));
                return Err(match error {
                    Error::Refused { status, message } => {
                        Error::RefreshRejected { status, message }
                    }
                    other => other,
                });
            }
        };
        log::info("[TWITCH] Refreshing tokens", json!({ "twitchId": user_id }));
        let obtained = Timestamp::now();
        let replaced = granted.refresh_token.filter(|token| !token.is_empty());
        let refresh = replaced.unwrap_or_else(|| refresh.to_owned());
        let seconds = granted.expires_in.unwrap_or_default();
        let scopes = granted.scope.join(" ");
        self.save(
            user_id,
            json!({
                "access_token": granted.access_token,
                "expires_at": obtained.as_second() + seconds,
                "expires_in": seconds,
                "obtainment_timestamp": time::iso(obtained),
                "refresh_token": refresh,
                "requires_refresh": false,
                "scope": scopes
            }),
        );
        Ok(UserTokens {
            access: granted.access_token.into(),
            refresh,
            expires: granted.expires_in.map(|seconds| expiry(obtained, seconds)),
            scopes: scopes.into(),
        })
    }

    /// Does not hold up the request that needed the token.
    fn save(&self, user_id: &str, mut changes: Value) {
        changes["updated_at"] = time::iso(Timestamp::now()).into();
        let database = Arc::clone(&self.database);
        let user = format!("eq.{user_id}");
        tokio::spawn(async move {
            let query = [("providerAccountId", user.as_str()), ("provider", "eq.twitch")];
            if let Err(error) = database.update("accounts", &query, &changes).await {
                let fields = json!({ "error": error.to_string() });
                log::error("[TWITCH] Could not save the result of a token refresh", fields);
            }
        });
    }

    async fn grant(&self, query: &[(&str, &str)]) -> Result<Granted, Error> {
        let request = self
            .http
            .post(format!("{}/token", self.config.auth_url))
            .query(&[
                ("client_id", &self.config.client_id),
                ("client_secret", &self.config.client_secret),
            ])
            .query(query);
        let answer = receive(request).await?;
        if !answer.is_success() {
            return Err(answer.refusal());
        }
        serde_json::from_slice(&answer.body).map_err(|_| Error::Unreadable("token"))
    }
}
