//! Streamer settings and which of them a subscription unlocks. Port of `settings.ts` and
//! `utils/subscription.ts`. A test in `packages/dota` keeps `data/settings.json` in step.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use serde_json::{json, Value};

use crate::packet::Object;

struct Catalog {
    defaults: Object,
    free_features: HashSet<String>,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let mut data: Value =
        serde_json::from_str(include_str!("../data/settings.json")).expect("valid settings data");
    let Value::Object(defaults) = data["defaults"].take() else {
        panic!("setting defaults must be an object");
    };
    let free_features = data["freeFeatures"]
        .as_array()
        .expect("a list of free features")
        .iter()
        .map(|feature| feature.as_str().expect("a feature name").to_owned())
        .collect();
    Catalog { defaults, free_features }
});

#[derive(Clone, Debug)]
pub struct Subscription {
    pub id: String,
    pub is_gift: bool,
    pub status: String,
    pub tier: String,
}

impl Subscription {
    /// A gift only counts once its credits have activated a regular subscription.
    pub fn is_active(&self) -> bool {
        !self.is_gift && matches!(self.status.as_str(), "ACTIVE" | "TRIALING")
    }
}

/// Unknown features need Pro.
pub fn can_access(feature: &str, subscription: Option<&Subscription>) -> bool {
    CATALOG.free_features.contains(feature)
        || subscription.is_some_and(|sub| sub.is_active() && sub.tier == "PRO")
}

/// The rows stored for one streamer.
#[derive(Clone, Debug, Default)]
pub struct Settings(HashMap<String, Value>);

impl Settings {
    pub fn new(rows: impl IntoIterator<Item = (String, Value)>) -> Self {
        Self(rows.into_iter().collect())
    }

    pub fn set(&mut self, key: &str, value: Value) {
        self.0.insert(key.to_owned(), value);
    }

    /// The stored value as it is, for keys that are not settings of the dashboard.
    pub fn stored(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }

    /// The stored value, or the default when it is missing or has the wrong type.
    pub fn raw(&self, key: &str) -> Value {
        let default = CATALOG.defaults.get(key).unwrap_or(&Value::Null);
        let Some(stored) = self.0.get(key) else {
            return default.clone();
        };
        // Older rows hold JSON inside a string.
        let parsed = stored.as_str().and_then(|text| serde_json::from_str(text).ok());
        normalize(key, parsed.as_ref().unwrap_or(stored), default)
    }

    /// Like `raw`, but switched off when the subscription does not include the feature.
    pub fn get(&self, key: &str, subscription: Option<&Subscription>) -> Value {
        if can_access(key, subscription) {
            return self.raw(key);
        }
        match CATALOG.defaults.get(key) {
            Some(Value::Bool(_)) => Value::Bool(false),
            Some(Value::Object(default)) => {
                let mut disabled = default.clone();
                disabled.insert("enabled".to_owned(), Value::Bool(false));
                Value::Object(disabled)
            }
            default => default.cloned().unwrap_or_default(),
        }
    }

    pub fn is_on(&self, key: &str, subscription: Option<&Subscription>) -> bool {
        self.get(key, subscription) == json!(true)
    }

    /// Whether one kind of automatic chat message, such as `midas`, is on.
    pub fn chatter_is_on(&self, chatter: &str, subscription: Option<&Subscription>) -> bool {
        can_access(&format!("chatters.{chatter}"), subscription)
            && self.raw("chatters")[chatter]["enabled"] == json!(true)
    }
}

fn normalize(key: &str, value: &Value, default: &Value) -> Value {
    let valid = match default {
        Value::Null => match key {
            "cosmeticsAnnounce" | "smokeActivated" => value.is_boolean(),
            "mmr" | "wlStatsDays" => value.is_number(),
            "wlStatsStartDate" => value.is_string(),
            _ => false,
        },
        Value::Bool(_) => value.is_boolean(),
        Value::Number(_) => value.is_number(),
        Value::String(_) => value.is_string(),
        Value::Array(_) => value.is_array(),
        Value::Object(default) => {
            let mut merged = default.clone();
            merged.extend(value.as_object().cloned().unwrap_or_default());
            return Value::Object(merged);
        }
    };
    if valid { value } else { default }.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pro() -> Subscription {
        Subscription {
            id: "s1".to_owned(),
            is_gift: false,
            status: "ACTIVE".to_owned(),
            tier: "PRO".to_owned(),
        }
    }

    fn settings(key: &str, value: Value) -> Settings {
        Settings::new([(key.to_owned(), value)])
    }

    #[test]
    fn unlocks_pro_features_for_active_pro_subscriptions_only() {
        assert!(can_access("mmr", None));
        assert!(!can_access("bets", None));
        assert!(can_access("bets", Some(&pro())));
        assert!(can_access("bets", Some(&Subscription { status: "TRIALING".into(), ..pro() })));
        assert!(!can_access("bets", Some(&Subscription { status: "CANCELED".into(), ..pro() })));
        assert!(!can_access("bets", Some(&Subscription { tier: "FREE".into(), ..pro() })));
        assert!(!can_access("bets", Some(&Subscription { is_gift: true, ..pro() })));
        assert!(!can_access("not-a-real-feature", None));
    }

    #[test]
    fn falls_back_to_the_default_for_missing_or_mistyped_values() {
        assert_eq!(Settings::default().raw("streamDelay"), json!(0));
        assert_eq!(settings("streamDelay", json!("soon")).raw("streamDelay"), json!(0));
        assert_eq!(settings("chatter", Value::Null).raw("chatter"), json!(true));
        assert_eq!(settings("wlStatsDays", json!(true)).raw("wlStatsDays"), Value::Null);
    }

    #[test]
    fn reads_values_stored_as_json_text() {
        assert_eq!(settings("streamDelay", json!("5000")).raw("streamDelay"), json!(5000));
        let date = settings("wlStatsStartDate", json!("2026-12-01"));
        assert_eq!(date.raw("wlStatsStartDate"), json!("2026-12-01"));
    }

    #[test]
    fn fills_in_the_missing_parts_of_an_object() {
        let bets = settings("betsInfo", json!({ "title": "Win?" })).raw("betsInfo");
        assert_eq!(bets["title"], "Win?");
        assert_eq!(bets["duration"], 240);
    }

    #[test]
    fn switches_off_what_the_subscription_does_not_include() {
        let stored = settings("bets", json!(true));
        assert!(!stored.is_on("bets", None));
        assert!(stored.is_on("bets", Some(&pro())));
        assert_eq!(stored.get("betsInfo", None)["enabled"], false);
        assert_eq!(settings("streamDelay", json!(9000)).get("streamDelay", None), json!(0));
    }

    #[test]
    fn checks_each_chatter_separately() {
        let stored = settings("chatters", json!({ "tip": { "enabled": false } }));
        assert!(!stored.chatter_is_on("tip", None));
        assert!(stored.chatter_is_on("pause", None));
        assert!(!stored.chatter_is_on("midas", None));
        assert!(stored.chatter_is_on("midas", Some(&pro())));
    }
}
