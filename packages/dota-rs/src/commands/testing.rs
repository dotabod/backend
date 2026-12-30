//! What the command tests share.

use dotabod_common::i18n::I18n;
use serde_json::{json, Value};

use crate::settings::{Settings, Subscription};
use crate::streamer::Streamer;

pub fn english() -> I18n {
    let text = include_str!("../../../dota/locales/en/translation.json");
    let messages: Value = serde_json::from_str(text).expect("valid translations");
    I18n::new(json!({ "en": messages }).as_object().expect("an object"))
}

/// A streamer with a Pro subscription.
pub fn pro(settings: &[(&str, Value)]) -> Streamer {
    let settings = settings.iter().map(|(key, value)| ((*key).to_owned(), value.clone()));
    Streamer {
        locale: "en".to_owned(),
        name: "Streamer".to_owned(),
        settings: Settings::new(settings),
        subscription: Some(Subscription {
            id: "s1".to_owned(),
            is_gift: false,
            status: "ACTIVE".to_owned(),
            tier: "PRO".to_owned(),
        }),
        ..Streamer::default()
    }
}
