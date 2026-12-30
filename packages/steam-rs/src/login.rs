//! Connects to Steam and logs on. Port of what the Node service uses of `steam-user` and
//! `steam-session`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use dotabod_common::log;
use prost::Message;
use serde_json::json;
use tokio::time::{sleep, timeout, Instant};

use crate::account::{encrypt, machine_id, Account, Credentials, Token};
use crate::connection::{servers, Connection, Lost, Packet};
use crate::proto::{
    emsg, AccessTokenRequest, AccessTokenResponse, BeginAuthRequest, BeginAuthResponse,
    DeviceDetails, Empty, GuardCodeRequest, Hello, IpAddress, LogOn, LogOnResponse,
    PollAuthRequest, PollAuthResponse, RsaKeyRequest, RsaKeyResponse,
};

const PROTOCOL_VERSION: u32 = 65580;
/// What Steam calls an unknown Linux and Windows 11.
const LINUX: i32 = -203;
const WINDOWS_11: i32 = 20;
/// An account that is not known yet.
const NO_ACCOUNT: u64 = 76_561_197_960_265_728;

const SERVERS_FRESH_FOR: Duration = Duration::from_secs(300);
const AVOID_FOR: Duration = Duration::from_secs(120);
const PICK_FROM: usize = 5;
const DIRECTORY_ATTEMPTS: u32 = 10;
const RETRY_AFTER: Duration = Duration::from_secs(1);
const RETRY_AT_MOST: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const LONGEST_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PASSWORD_TIMEOUT: Duration = Duration::from_secs(30);
const LOG_ON_TIMEOUT: Duration = Duration::from_secs(5);

/// The results of Steam that need their own handling.
pub mod result {
    pub const OK: i32 = 1;
    pub const FAIL: i32 = 2;
    pub const NO_CONNECTION: i32 = 3;
    pub const INVALID_PASSWORD: i32 = 5;
    pub const SERVICE_UNAVAILABLE: i32 = 20;
    pub const TRY_ANOTHER_SERVER: i32 = 48;
    pub const NEEDS_EMAIL_CODE: i32 = 63;
    pub const WRONG_EMAIL_CODE: i32 = 65;
    pub const NEEDS_APP_CODE: i32 = 85;
    pub const WRONG_APP_CODE: i32 = 88;
}

/// How Steam Guard wants a login to be approved.
mod approval {
    pub const NONE: i32 = 1;
    pub const EMAIL_CODE: i32 = 2;
    pub const APP_CODE: i32 = 3;
}

/// Trying again at once would not help.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    NeedsCode {
        by_email: bool,
    },
    /// The result is zero if Steam did not answer at all.
    Refused {
        result: i32,
        message: String,
    },
}

impl Refusal {
    pub fn from_result(result: i32) -> Self {
        Self::Refused { result, message: name(result) }
    }
}

enum Problem {
    /// Worth another try after a while.
    Busy,
    Refused(Refusal),
}

impl From<Lost> for Problem {
    fn from(_: Lost) -> Self {
        Self::Busy
    }
}

impl From<i32> for Problem {
    fn from(result: i32) -> Self {
        match result {
            result::FAIL | result::SERVICE_UNAVAILABLE | result::TRY_ANOTHER_SERVER => Self::Busy,
            result::NEEDS_EMAIL_CODE => Self::Refused(Refusal::NeedsCode { by_email: true }),
            result::NEEDS_APP_CODE | result::WRONG_APP_CODE => {
                Self::Refused(Refusal::NeedsCode { by_email: false })
            }
            result => Self::Refused(Refusal::from_result(result)),
        }
    }
}

/// Kept from one logon to the next, so that a lost connection does not need the password.
struct Identity {
    details: LogOn,
    steam_id: u64,
    password: Option<Password>,
    /// A saved token is exchanged for a newer one once after logging on.
    renew: bool,
}

#[derive(Clone)]
struct Password {
    name: String,
    text: String,
}

impl Identity {
    fn new(credentials: Credentials, cell_id: Option<u32>) -> Self {
        let (steam_id, access_token, password, machine_name, machine) = match credentials {
            Credentials::Token(Token { text, steam_id }) => {
                (steam_id, Some(text), None, "", steam_id.to_string())
            }
            Credentials::Password { name, password } => {
                let password = Password { name: name.clone(), text: password };
                (NO_ACCOUNT, None, Some(password), "dotabod", name)
            }
        };
        let details = LogOn {
            protocol_version: Some(PROTOCOL_VERSION),
            cell_id,
            client_language: Some("english".to_owned()),
            client_os_type: Some(LINUX as u32),
            should_remember_password: Some(true),
            obfuscated_private_ip: Some(IpAddress { v4: Some(0) }),
            machine_id: Some(machine_id(&machine)),
            chat_mode: Some(2),
            machine_name: Some(machine_name.to_owned()),
            supports_rate_limit_response: Some(true),
            access_token,
            ..LogOn::default()
        };
        Self { details, steam_id, renew: password.is_none(), password }
    }
}

pub struct Login {
    account: Arc<Account>,
    http: reqwest::Client,
    api: String,
    identity: Option<Identity>,
    guard_code: Option<String>,
    servers: Vec<String>,
    servers_from: Instant,
    avoided: HashMap<String, Instant>,
    connect_timeout: Duration,
}

impl Login {
    pub fn new(account: Arc<Account>, http: reqwest::Client, api: String) -> Self {
        Self {
            account,
            http,
            api,
            identity: None,
            guard_code: None,
            servers: Vec::new(),
            servers_from: Instant::now(),
            avoided: HashMap::new(),
            connect_timeout: CONNECT_TIMEOUT,
        }
    }

    /// Reads the credentials again for the next logon.
    pub fn forget_identity(&mut self) {
        self.identity = None;
    }

    pub fn set_guard_code(&mut self, code: String) {
        self.guard_code = Some(code);
    }

    /// Returns a connection that is logged on, and how often it needs a heartbeat.
    pub async fn open(&mut self) -> Result<(Connection, Duration), Refusal> {
        let mut identity = match self.identity.take() {
            Some(identity) => identity,
            None => match self.account.credentials() {
                Ok(credentials) => Identity::new(credentials, self.account.cell_id()),
                Err(message) => return Err(Refusal::Refused { result: 0, message }),
            },
        };
        let opened = self.keep_trying(&mut identity).await;
        self.identity = Some(identity);
        opened
    }

    async fn keep_trying(
        &mut self,
        identity: &mut Identity,
    ) -> Result<(Connection, Duration), Refusal> {
        let mut failures = 0;
        let mut pause = Duration::ZERO;
        loop {
            let server = match self.pick_server(identity.details.cell_id()).await {
                Ok(server) => server,
                Err(message) => {
                    failures += 1;
                    if failures == DIRECTORY_ATTEMPTS {
                        return Err(Refusal::Refused { result: 0, message });
                    }
                    sleep(RETRY_AFTER).await;
                    continue;
                }
            };
            // Only a local fake has a directory without encryption.
            let scheme = if self.api.starts_with("http://") { "ws" } else { "wss" };
            let address = format!("{scheme}://{server}/cmsocket/");
            let Ok(opened) = timeout(self.connect_timeout, Connection::open(&address)).await else {
                self.connect_timeout = (self.connect_timeout * 2).min(LONGEST_CONNECT_TIMEOUT);
                continue;
            };
            let Ok(mut connection) = opened else {
                self.avoided.insert(server, Instant::now());
                sleep(RETRY_AFTER).await;
                continue;
            };
            match self.log_on(&mut connection, identity).await {
                Ok(heartbeat) => {
                    self.connect_timeout = CONNECT_TIMEOUT;
                    return Ok((connection, heartbeat));
                }
                Err(Problem::Refused(refusal)) => return Err(refusal),
                Err(Problem::Busy) => {
                    drop(connection);
                    self.avoided.insert(server, Instant::now());
                    pause = (pause * 2).clamp(RETRY_AFTER, RETRY_AT_MOST);
                    sleep(pause).await;
                }
            }
        }
    }

    async fn pick_server(&mut self, cell_id: u32) -> Result<String, String> {
        if self.servers.is_empty() || self.servers_from.elapsed() > SERVERS_FRESH_FOR {
            self.servers = servers(&self.http, &self.api, cell_id).await?;
            self.servers_from = Instant::now();
        }
        self.avoided.retain(|_, since| since.elapsed() < AVOID_FOR);
        if self.servers.iter().all(|server| self.avoided.contains_key(server)) {
            self.avoided.clear();
        }
        let usable = self.servers.iter().filter(|server| !self.avoided.contains_key(*server));
        let best: Vec<_> = usable.take(PICK_FROM).collect();
        fastrand::choice(best).cloned().ok_or_else(|| "No Steam servers available".to_owned())
    }

    async fn log_on(
        &mut self,
        connection: &mut Connection,
        identity: &mut Identity,
    ) -> Result<Duration, Problem> {
        connection.steam_id = identity.steam_id;
        if let Some(password) = identity.password.clone() {
            let machine_id = identity.details.machine_id.clone();
            let login = self.exchange_password(connection, &password, machine_id);
            let token = timeout(PASSWORD_TIMEOUT, login).await.map_err(|_| Problem::Busy)??;
            self.account.save_token(&token.text);
            connection.steam_id = token.steam_id;
            identity.steam_id = token.steam_id;
            identity.details.access_token = Some(token.text);
            identity.password = None;
        }
        connection.send(emsg::LOG_ON, &identity.details).await?;
        let answer = async {
            loop {
                let packet = connection.next().await?;
                if packet.kind == emsg::LOG_ON_RESPONSE {
                    return LogOnResponse::decode(packet.body).map_err(|_| Lost);
                }
            }
        };
        let answer = timeout(LOG_ON_TIMEOUT, answer).await.map_err(|_| Problem::Busy)??;
        if answer.result() != result::OK {
            return Err(answer.result().into());
        }
        identity.details.last_session_id = Some(connection.session_id as u32);
        identity.details.client_instance_id = answer.client_instance_id;
        identity.details.cell_id = answer.cell_id;
        self.account.save_cell_id(answer.cell_id());
        Ok(Duration::from_secs(answer.heartbeat_seconds().max(1) as u64))
    }

    /// Steam no longer takes the password itself for a logon, only a token.
    async fn exchange_password(
        &mut self,
        connection: &mut Connection,
        password: &Password,
        machine_id: Option<Vec<u8>>,
    ) -> Result<Token, Problem> {
        let name = Some(password.name.clone());
        connection.send(emsg::HELLO, &Hello { protocol_version: Some(PROTOCOL_VERSION) }).await?;
        let request = RsaKeyRequest { account_name: name.clone() };
        let key: RsaKeyResponse = ask(connection, "GetPasswordRSAPublicKey", &request).await?;
        let request = BeginAuthRequest {
            account_name: name,
            encrypted_password: Some(
                encrypt(&password.text, key.modulus(), key.exponent()).ok_or(Problem::Busy)?,
            ),
            encryption_timestamp: key.timestamp,
            remember_login: Some(true),
            persistence: Some(1),
            website_id: Some("Unknown".to_owned()),
            device: Some(DeviceDetails {
                name: Some("dotabod".to_owned()),
                platform_type: Some(1),
                os_type: Some(WINDOWS_11),
                gaming_device_type: Some(1),
                machine_id,
            }),
            guard_data: self.account.guard_token(&password.name),
        };
        let begun: BeginAuthResponse =
            ask(connection, "BeginAuthSessionViaCredentials", &request).await?;
        self.approve(connection, &begun).await?;

        let mut request = PollAuthRequest {
            client_id: Some(begun.client_id()),
            request_id: Some(begun.request_id().to_vec()),
        };
        loop {
            let polled = ask(connection, "PollAuthSessionStatus", &request).await;
            let status: PollAuthResponse = polled.map_err(|_| Problem::Busy)?;
            if let Some(token) = status.new_guard_data.filter(|token| !token.is_empty()) {
                self.account.save_guard_token(&password.name, &token);
            }
            if let Some(token) = status.refresh_token.filter(|token| !token.is_empty()) {
                return Token::parse(token).ok_or(Problem::Busy);
            }
            if let Some(client_id @ 1..) = status.new_client_id {
                request.client_id = Some(client_id);
            }
            sleep(Duration::from_secs_f32(begun.interval().clamp(0.1, 30.0))).await;
        }
    }

    /// Uses the code that was typed in, if Steam Guard asks for one.
    async fn approve(
        &mut self,
        connection: &mut Connection,
        begun: &BeginAuthResponse,
    ) -> Result<(), Problem> {
        let offers = |kind| begun.confirmations.iter().any(|offer| offer.kind() == kind);
        if offers(approval::NONE) {
            return Ok(());
        }
        let by_email = offers(approval::EMAIL_CODE);
        let needs_code = || Problem::Refused(Refusal::NeedsCode { by_email });
        let request = GuardCodeRequest {
            client_id: Some(begun.client_id()),
            steam_id: Some(begun.steam_id()),
            code: Some(self.guard_code.take().ok_or_else(needs_code)?),
            kind: Some(if by_email { approval::EMAIL_CODE } else { approval::APP_CODE }),
        };
        let kind = emsg::SERVICE_METHOD_CALL_NON_AUTHED;
        let packet =
            call(connection, kind, "UpdateAuthSessionWithSteamGuardCode", &request).await?;
        match packet.header.result() {
            result::OK => Ok(()),
            result::WRONG_EMAIL_CODE | result::WRONG_APP_CODE => Err(needs_code()),
            other => Err(other.into()),
        }
    }

    /// Asks for a newer token if this logon used a saved one. Returns the job of the answer.
    pub async fn renew_token(&mut self, connection: &mut Connection) -> Result<Option<u64>, Lost> {
        let Some(identity) = self.identity.as_mut().filter(|identity| identity.renew) else {
            return Ok(None);
        };
        identity.renew = false;
        let request = AccessTokenRequest {
            refresh_token: identity.details.access_token.clone(),
            steam_id: Some(identity.steam_id),
            renewal_type: Some(1),
        };
        let method = "Authentication.GenerateAccessTokenForApp#1";
        connection.call(emsg::SERVICE_METHOD_CALL, method, &request).await.map(Some)
    }

    pub fn token_renewed(&mut self, packet: Packet) {
        let result = packet.header.result();
        if result != result::OK {
            let result = name(result);
            log::warn("[STEAM] Refresh token was not renewed", json!({ "result": result }));
            return;
        }
        // Steam only sends one if the old token is close to its end.
        let renewed = AccessTokenResponse::decode(packet.body).unwrap_or_default().refresh_token;
        let renewed = renewed.filter(|token| !token.is_empty());
        if let (Some(token), Some(identity)) = (renewed, &mut self.identity) {
            self.account.save_token(&token);
            identity.details.access_token = Some(token);
        }
    }
}

/// Tells Steam that the session is over, so it does not linger next to the one that follows.
pub async fn log_off(connection: &mut Connection) -> Result<(), Lost> {
    connection.send(emsg::LOG_OFF, &Empty {}).await?;
    connection.close().await
}

async fn call(
    connection: &mut Connection,
    kind: u32,
    method: &str,
    request: &impl Message,
) -> Result<Packet, Lost> {
    let job = connection.call(kind, &format!("Authentication.{method}#1"), request).await?;
    loop {
        let packet = connection.next().await?;
        if packet.kind == emsg::SERVICE_METHOD_RESPONSE && packet.header.target_job == Some(job) {
            return Ok(packet);
        }
    }
}

async fn ask<A: Message + Default>(
    connection: &mut Connection,
    method: &str,
    request: &impl Message,
) -> Result<A, Problem> {
    let packet = call(connection, emsg::SERVICE_METHOD_CALL_NON_AUTHED, method, request).await?;
    match packet.header.result() {
        result::OK => A::decode(packet.body).map_err(|_| Problem::Busy),
        other => Err(other.into()),
    }
}

/// The results that a logon can end with, by the names of the Node library.
pub fn name(result: i32) -> String {
    let name = match result {
        0 => "Invalid",
        result::FAIL => "Fail",
        result::NO_CONNECTION => "NoConnection",
        result::INVALID_PASSWORD => "InvalidPassword",
        6 => "LoggedInElsewhere",
        7 => "InvalidProtocolVer",
        8 => "InvalidParam",
        15 => "AccessDenied",
        16 => "Timeout",
        17 => "Banned",
        18 => "AccountNotFound",
        result::SERVICE_UNAVAILABLE => "ServiceUnavailable",
        21 => "NotLoggedOn",
        26 => "Revoked",
        27 => "Expired",
        34 => "LogonSessionReplaced",
        43 => "AccountDisabled",
        result::TRY_ANOTHER_SERVER => "TryAnotherCM",
        50 => "AlreadyLoggedInElsewhere",
        73 => "AccountLockedDown",
        84 => "RateLimitExceeded",
        87 => "AccountLoginDeniedThrottle",
        other => return other.to_string(),
    };
    name.to_owned()
}
