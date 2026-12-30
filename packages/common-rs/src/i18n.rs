//! Chat translations. Follows the i18next rules that the locale files rely on: plurals,
//! contexts, `{{name}}` and `{{- name}}` variables, and `$t(key)` nesting.

use std::collections::HashMap;

use fixed_decimal::Decimal;
use icu_locale_core::Locale;
use icu_plurals::{PluralCategory, PluralOperands, PluralRules, PluralRulesOptions};
use serde_json::Value;

use crate::Object;

const FALLBACK: &str = "en";
/// A translation that nests itself must not overflow the stack.
const MAX_DEPTH: u8 = 8;

struct Language {
    messages: HashMap<String, String>,
}

pub struct I18n {
    languages: HashMap<String, Language>,
    plurals: HashMap<String, PluralRules>,
}

impl I18n {
    /// `resources` maps each language to the contents of its `translation.json`.
    pub fn new(resources: &Object) -> Self {
        let mut languages = HashMap::new();
        let mut plurals = HashMap::new();
        for (code, tree) in resources {
            // i18next looks for Tagalog under its newer name, "fil", so Node answers in English.
            if code.starts_with("tl") {
                continue;
            }
            let mut messages = HashMap::new();
            flatten("", tree, &mut messages);
            languages.insert(code.clone(), Language { messages });
            if let Some(rules) = plural_rules(code) {
                plurals.insert(code.clone(), rules);
            }
        }
        Self { languages, plurals }
    }

    /// Returns the key itself when no language has it. `options` may hold `count` and
    /// `context` besides the variables.
    pub fn t(&self, language: &str, key: &str, options: &Value) -> String {
        let empty = Object::new();
        self.translate(language, key, options.as_object().unwrap_or(&empty), 0)
    }

    fn translate(&self, language: &str, key: &str, options: &Object, depth: u8) -> String {
        let Some(message) = self.find(language, key, options) else {
            return key.to_owned();
        };
        let escape = options.get("interpolation").is_none_or(|i| i["escapeValue"] != false);
        let text = fill(message, "{{-", options, false);
        let text = fill(&text, "{{", options, escape);
        // A variable that contains `$t(` came from a viewer, so leave it alone.
        if text.matches("$t(").count() > message.matches("$t(").count() {
            return text;
        }
        self.nest(&text, language, options, depth)
    }

    fn find(&self, language: &str, key: &str, options: &Object) -> Option<&str> {
        let base = language.split('-').next().unwrap_or_default();
        let mut codes = vec![language];
        codes.extend([base, FALLBACK].into_iter().filter(|code| *code != language));
        codes.into_iter().find_map(|code| {
            let messages = &self.languages.get(code)?.messages;
            self.candidates(code, key, options)
                .iter()
                .find_map(|name| messages.get(name))
                .map(String::as_str)
        })
    }

    /// Most specific first.
    fn candidates(&self, code: &str, key: &str, options: &Object) -> Vec<String> {
        let count = options.get("count").and_then(Value::as_f64);
        let plural = count.map(|count| self.plural(code, count));
        let context = options.get("context").map(to_text).filter(|context| !context.is_empty());
        let mut names = Vec::new();
        for name in
            context.map(|context| format!("{key}_{context}")).into_iter().chain([key.into()])
        {
            if count == Some(0.0) {
                names.push(format!("{name}_zero"));
            }
            names.extend(plural.map(|plural| format!("{name}_{plural}")));
            names.push(name);
        }
        names
    }

    fn plural(&self, code: &str, count: f64) -> &'static str {
        let operands = Decimal::try_from_str(&count.abs().to_string());
        let (Some(rules), Ok(operands)) = (self.plurals.get(code), operands) else {
            return "other";
        };
        match rules.category_for(PluralOperands::from(&operands)) {
            PluralCategory::Zero => "zero",
            PluralCategory::One => "one",
            PluralCategory::Two => "two",
            PluralCategory::Few => "few",
            PluralCategory::Many => "many",
            PluralCategory::Other => "other",
        }
    }

    fn nest(&self, text: &str, language: &str, options: &Object, depth: u8) -> String {
        let mut output = String::new();
        let mut rest = text;
        while let Some((before, after)) = rest.split_once("$t(") {
            let Some((call, tail)) = after.split_once(')').filter(|_| depth < MAX_DEPTH) else {
                break;
            };
            output.push_str(before);
            let (key, own_options) = match call.split_once(',') {
                Some((key, json)) => (key.trim(), serde_json::from_str::<Object>(json).ok()),
                None => (call.trim(), None),
            };
            let mut nested = options.clone();
            nested.extend(own_options.unwrap_or_default());
            output.push_str(&self.translate(language, key, &nested, depth + 1));
            rest = tail;
        }
        output + rest
    }
}

fn plural_rules(code: &str) -> Option<PluralRules> {
    // This library has a singular for Vietnamese. Node and the locale files do not.
    if code.starts_with("vi") {
        return None;
    }
    let locale = Locale::try_from_str(code).ok()?;
    PluralRules::try_new(locale.into(), PluralRulesOptions::default()).ok()
}

/// Empty strings are untranslated, so they are left out and the fallback is used.
fn flatten(prefix: &str, value: &Value, messages: &mut HashMap<String, String>) {
    match value {
        Value::Object(children) => {
            for (key, child) in children {
                let name = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
                flatten(&name, child, messages);
            }
        }
        Value::String(text) if !text.is_empty() => {
            messages.insert(prefix.to_owned(), text.clone());
        }
        _ => {}
    }
}

/// Replaces every variable that starts with `open`, leaving unknown ones as they are. Inserted
/// text is not searched again.
fn fill(text: &str, open: &str, options: &Object, escape: bool) -> String {
    let mut output = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(open) {
        let Some((name, tail)) = after.split_once("}}") else {
            break;
        };
        output.push_str(before);
        match options.get(name.trim()).map(to_text) {
            Some(value) if escape => output.push_str(&escape_html(&value)),
            Some(value) => output.push_str(&value),
            None => output.extend([open, name, "}}"]),
        }
        rest = tail;
    }
    output + rest
}

/// Text as JavaScript prints it, so 5.0 is "5".
fn to_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.as_f64().map(|n| n.to_string()).unwrap_or_default(),
        other => other.to_string(),
    }
}

fn escape_html(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            '/' => output.push_str("&#x2F;"),
            other => output.push(other),
        }
    }
    output
}
