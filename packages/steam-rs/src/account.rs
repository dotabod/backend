//! Who to log on as, and the files that make the next logon work without a password.

use std::fs;
use std::io;
use std::path::PathBuf;

use aws_lc_rs::digest;
use aws_lc_rs::rsa::{Pkcs1PublicEncryptingKey, PublicEncryptingKey, PublicKeyComponents};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use dotabod_common::log;
use jiff::Timestamp;
use serde_json::{json, Value};

/// A token this close to its end could run out during the session.
const TOKEN_MARGIN_SECONDS: i64 = 60 * 60;
const CELL_ID: &str = "cell_id";

pub struct Account {
    pub name: Option<String>,
    pub password: Option<String>,
    /// Takes the place of the saved token.
    pub refresh_token: Option<String>,
    /// The Docker volume. The Node service uses the same files.
    pub folder: PathBuf,
}

pub enum Credentials {
    Token(Token),
    Password { name: String, password: String },
}

#[derive(Clone)]
pub struct Token {
    pub text: String,
    pub steam_id: u64,
}

impl Token {
    /// Only accepts refresh tokens for the Steam client.
    pub fn parse(text: String) -> Option<Self> {
        let claims = claims(&text)?;
        if claims["iss"] != "steam" || !is_for(&claims, "client") {
            return None;
        }
        let steam_id = claims["sub"].as_str()?.parse().ok()?;
        Some(Self { text, steam_id })
    }

    fn is_expired(&self) -> bool {
        let expires = claims(&self.text).and_then(|claims| claims["exp"].as_i64()).unwrap_or(0);
        expires != 0 && expires < Timestamp::now().as_second() + TOKEN_MARGIN_SECONDS
    }
}

fn claims(token: &str) -> Option<Value> {
    let [_, claims, _] = token.split('.').collect::<Vec<_>>()[..] else { return None };
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims.trim_end_matches('=')).ok()?).ok()
}

fn is_for(claims: &Value, audience: &str) -> bool {
    claims["aud"].as_array().is_some_and(|list| list.iter().any(|entry| entry == audience))
}

impl Account {
    /// Prefers a token, which works without asking the login servers.
    pub fn credentials(&self) -> Result<Credentials, String> {
        let token = self.refresh_token.clone().or_else(|| self.read("refresh_token"));
        if let Some(text) = token {
            match Token::parse(text) {
                None => log::warn(
                    "[STEAM] Refresh token is not usable; using password login",
                    json!({}),
                ),
                Some(token) if token.is_expired() => {
                    log::info(
                        "[STEAM] Saved refresh token expired; using password login",
                        json!({}),
                    );
                }
                Some(token) => {
                    log::info("[STEAM] Logging on with saved refresh token", json!({}));
                    return Ok(Credentials::Token(token));
                }
            }
        }
        // Several accounts can be listed, but only one is used.
        let first = |list: &Option<String>| Some(list.as_ref()?.split('|').next()?.to_owned());
        let (Some(name), Some(password)) = (first(&self.name), first(&self.password)) else {
            return Err("STEAM_USER or STEAM_PASS not set".to_owned());
        };
        log::info("[STEAM] Logging on with username + password", json!({}));
        Ok(Credentials::Password { name, password })
    }

    pub fn save_token(&self, token: &str) {
        match self.write("refresh_token", token) {
            Ok(()) => log::info("[STEAM] Saved refresh token", json!({})),
            Err(error) => log::error(
                "[STEAM] Failed to persist refresh token",
                json!({ "error": error.to_string() }),
            ),
        }
    }

    pub fn forget_token(&self) {
        let _ = fs::remove_file(self.folder.join("refresh_token"));
    }

    /// Proves that Steam Guard already approved this machine.
    pub fn guard_token(&self, name: &str) -> Option<Vec<u8>> {
        let token = self.read(&guard_file(name))?;
        is_for(&claims(&token)?, "machine").then(|| token.into_bytes())
    }

    pub fn save_guard_token(&self, name: &str, token: &str) {
        if let Err(error) = self.write(&guard_file(name), token) {
            let error = error.to_string();
            log::error("[STEAM] Failed to persist machine token", json!({ "error": error }));
        }
    }

    /// Where Steam thinks we are, which decides the servers it offers.
    pub fn cell_id(&self) -> Option<u32> {
        self.read(CELL_ID).and_then(|id| id.parse().ok())
    }

    pub fn save_cell_id(&self, id: u32) {
        // Without it Steam looks at our address instead.
        let _ = self.write(CELL_ID, &id.to_string());
    }

    /// `healthcheck.sh` reads this file. It expects exactly these bytes.
    pub fn save_health(&self, ready: bool) {
        let now = Timestamp::now().as_millisecond();
        // Without the file the health check fails, which is right if it cannot be written.
        let _ =
            self.write("gc-health.json", &format!(r#"{{"gcReady":{ready},"updatedAt":{now}}}"#));
    }

    fn read(&self, file: &str) -> Option<String> {
        let text = fs::read_to_string(self.folder.join(file)).ok()?;
        Some(text.trim().to_owned()).filter(|text| !text.is_empty())
    }

    fn write(&self, file: &str, text: &str) -> io::Result<()> {
        fs::create_dir_all(&self.folder)?;
        fs::write(self.folder.join(file), text)
    }
}

fn guard_file(name: &str) -> String {
    format!("machineAuthToken.{}.txt", name.to_lowercase())
}

/// A made-up machine that stays the same for an account, in the format of the Steam client.
pub fn machine_id(account: &str) -> Vec<u8> {
    let mut id = b"\0MessageObject\0".to_vec();
    for key in ["BB3", "FF2", "3B3"] {
        let text = format!("SteamUser Hash {key} {account}");
        let hash = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, text.as_bytes());
        let hash: String = hash.as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
        id.extend(format!("\u{1}{key}\0{hash}\0").bytes());
    }
    id.extend([8, 8]);
    id
}

/// Encrypts a password with the key that Steam sends, given as hexadecimal numbers.
pub fn encrypt(password: &str, modulus: &str, exponent: &str) -> Option<String> {
    let key = PublicKeyComponents { n: from_hex(modulus)?, e: from_hex(exponent)? };
    let key: PublicEncryptingKey = key.try_into().ok()?;
    let key = Pkcs1PublicEncryptingKey::new(key).ok()?;
    let mut encrypted = vec![0; key.key_size_bytes()];
    let encrypted = key.encrypt(password.as_bytes(), &mut encrypted).ok()?;
    Some(STANDARD.encode(encrypted))
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    // The exponent can come without its leading zero.
    let digits = if text.len().is_multiple_of(2) { text.to_owned() } else { format!("0{text}") };
    let digits = digits.as_bytes().chunks(2);
    digits.map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(claims: &Value) -> String {
        format!("e30.{}.c2ln", URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    fn token(audience: &str, expires_in: i64) -> String {
        let expires = Timestamp::now().as_second() + expires_in;
        let audience = [audience, "derive"];
        jwt(&json!({ "iss": "steam", "sub": "76561198000000001", "aud": audience, "exp": expires }))
    }

    fn account(test: &str, refresh_token: Option<String>) -> Account {
        let folder = std::env::temp_dir().join(format!("steam-{test}-{}", std::process::id()));
        let (name, password) = (Some("One|Two".to_owned()), Some("secret|other".to_owned()));
        Account { name, password, refresh_token, folder }
    }

    fn uses_token(account: &Account) -> bool {
        match account.credentials().unwrap() {
            Credentials::Token(token) => token.steam_id == 76_561_198_000_000_001,
            Credentials::Password { name, password } => {
                assert_eq!((name.as_str(), password.as_str()), ("One", "secret"));
                false
            }
        }
    }

    #[test]
    fn falls_back_to_the_password_without_a_good_token() {
        for bad in [token("client", 3_000), token("web", 90_000), jwt(&json!({})), "x".to_owned()] {
            assert!(!uses_token(&account("unused", Some(bad))));
        }
        assert!(uses_token(&account("unused", Some(token("client", 90_000)))));
    }

    #[test]
    fn keeps_tokens_and_health_in_the_volume() {
        let account = account("volume", None);
        assert!(!uses_token(&account));
        account.save_token(&token("client", 90_000));
        assert!(uses_token(&account));
        account.forget_token();
        assert!(!uses_token(&account));

        assert_eq!(account.guard_token("One"), None);
        let guard = token("machine", 0);
        account.save_guard_token("One", &guard);
        assert!(account.folder.join("machineAuthToken.one.txt").exists());
        assert_eq!(account.guard_token("ONE"), Some(guard.into_bytes()));
        account.save_guard_token("One", "not a token");
        assert_eq!(account.guard_token("One"), None);

        assert_eq!(account.cell_id(), None);
        account.save_cell_id(66);
        assert_eq!(account.cell_id(), Some(66));

        account.save_health(true);
        let health = account.read("gc-health.json").unwrap();
        assert!(health.starts_with(r#"{"gcReady":true,"updatedAt":1"#) && health.len() == 42);
        fs::remove_dir_all(&account.folder).unwrap();
    }

    #[test]
    fn encrypts_only_with_a_real_key() {
        let modulus = "c3".repeat(255) + "c5";
        for exponent in ["010001", "10001"] {
            let encrypted = encrypt("hunter2", &modulus, exponent).unwrap();
            assert_eq!(STANDARD.decode(encrypted).unwrap().len(), 256);
        }
        assert_eq!(encrypt("hunter2", "", "010001"), None);
        assert_eq!(encrypt("hunter2", "zz", "010001"), None);
    }
}
