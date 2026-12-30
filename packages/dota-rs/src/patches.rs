//! Notices new Dota patches. Port of `dota-patch-checker.ts`.

use std::time::Duration;

use dotabod_common::log;
use jiff::Timestamp;
use reqwest::Client;
use serde_json::{json, Value};

pub const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
const URL: &str = "https://www.dota2.com/datafeed/patchnoteslist?language=english";
const TIMEOUT: Duration = Duration::from_secs(30);
/// The site often fails once. Only report it after half an hour.
const FAILURES_BEFORE_REPORT: u32 = 6;

struct Patch {
    version: String,
    /// In Unix seconds, like all times here.
    published: i64,
}

pub struct PatchChecker {
    http: Client,
    url: String,
    latest: Option<Patch>,
    checked: i64,
    failures: u32,
}

impl PatchChecker {
    pub fn new(http: Client, url: Option<String>) -> Self {
        Self {
            http,
            url: url.unwrap_or_else(|| URL.to_owned()),
            latest: None,
            checked: 0,
            failures: 0,
        }
    }

    /// Returns the version of a patch published since the previous check. The first check only
    /// remembers the current one.
    pub async fn check(&mut self) -> Option<String> {
        let current = match self.load().await {
            Ok(Some(patch)) => patch,
            Ok(None) => {
                self.failures = 0;
                log::warn("[DotaPatchChecker] No patch data found in API response", json!({}));
                return None;
            }
            Err(error) => {
                self.failures += 1;
                let report =
                    if self.failures == FAILURES_BEFORE_REPORT { log::error } else { log::warn };
                let message = "[DotaPatchChecker] Error checking for new Dota 2 patch:";
                report(message, json!({ "error": error }));
                return None;
            }
        };
        self.failures = 0;
        let checked = std::mem::replace(&mut self.checked, Timestamp::now().as_second());
        let Patch { version, published } = &current;
        let Some(latest) = &self.latest else {
            log::info(
                &format!(
                    "[DotaPatchChecker] Initial patch version: {version} (timestamp: {published})"
                ),
                json!({}),
            );
            self.latest = Some(current);
            return None;
        };
        if *published <= latest.published || *published <= checked {
            return None;
        }
        log::info(
            &format!(
                "[DotaPatchChecker] New patch detected: {version} (timestamp: {published}, previous: {})",
                latest.version
            ),
            json!({}),
        );
        let version = version.clone();
        self.latest = Some(current);
        Some(version)
    }

    /// The list is sorted, with the newest patch last.
    async fn load(&self) -> Result<Option<Patch>, String> {
        let request = self.http.get(&self.url).timeout(TIMEOUT).send();
        let response = request.await.and_then(reqwest::Response::error_for_status);
        let list: Value =
            response.map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;
        let patches = list["patches"].as_array().ok_or("the answer has no list of patches")?;
        let Some(patch) = patches.last() else {
            return Ok(None);
        };
        let version = patch["patch_name"].as_str();
        let published = patch["patch_timestamp"].as_i64();
        let (Some(version), Some(published)) = (version, published) else {
            return Err("the latest patch has no version or time".to_owned());
        };
        Ok(Some(Patch { version: version.to_owned(), published }))
    }
}
