//! Now and then adds "Also try !x" to an answer. Port of `suggest-command.ts`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use dotabod_common::i18n::I18n;
use serde_json::json;

use super::table::COMMANDS;
use crate::streamer::Streamer;

/// Commands that suggest each other. These are the names viewers see, so a few are aliases.
const CLUSTERS: &[&[&str]] = &[
    &["today", "lgs", "wl"],
    &["np", "gm", "avg", "smurfs", "ranked"],
    &["mmr", "profile", "opendota", "dotabuff"],
    &["hero", "items", "aghs", "shard", "innate", "builds"],
    &["gpm", "xpm", "apm"],
    &["rosh", "spectators", "winprobability"],
];
const EVERY: u32 = 4;
const REPEAT_AFTER: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
struct Channel {
    uses: u32,
    last: Option<(&'static str, Instant)>,
}

#[derive(Default)]
pub struct Suggestions(HashMap<String, Channel>);

impl Suggestions {
    /// The hint for this use of a command, which is mostly none.
    pub fn next(
        &mut self,
        i18n: &I18n,
        streamer: &Streamer,
        channel_id: &str,
        command: &str,
        now: Instant,
    ) -> Option<String> {
        let mut related = CLUSTERS
            .iter()
            .filter(|cluster| cluster.contains(&command))
            .flat_map(|cluster| cluster.iter().copied())
            .filter(|other| *other != command)
            .peekable();
        related.peek()?;
        if !streamer.is_on("commandSuggestions") {
            return None;
        }
        let channel = self.0.entry(channel_id.to_owned()).or_default();
        channel.uses = (channel.uses + 1) % EVERY;
        if channel.uses != 0 {
            return None;
        }
        let recent = channel.last.filter(|(_, at)| now.duration_since(*at) < REPEAT_AFTER);
        let suggested = related.find(|other| {
            recent.is_none_or(|(last, _)| last != *other) && is_enabled(streamer, other)
        })?;
        channel.last = Some((suggested, now));
        let options = json!({ "cmd": format!("!{suggested}") });
        Some(i18n.t(&streamer.locale, "commandSuggestion", &options))
    }
}

/// Node looks up the name only, so a suggested alias always counts as enabled.
fn is_enabled(streamer: &Streamer, name: &str) -> bool {
    let command = COMMANDS.iter().find(|command| command.name == name);
    command.and_then(|command| command.setting).is_none_or(|setting| streamer.is_on(setting))
}

#[cfg(test)]
mod tests {
    use super::super::table::Role;
    use super::super::testing::{english, pro};
    use super::*;
    use serde_json::Value;

    fn after(
        suggestions: &mut Suggestions,
        streamer: &Streamer,
        command: &str,
        uses: u32,
        now: Instant,
    ) -> Option<String> {
        let i18n = english();
        (0..uses).map(|_| suggestions.next(&i18n, streamer, "1", command, now)).last().flatten()
    }

    #[test]
    fn suggests_a_related_command_every_fourth_time() {
        let (mut suggestions, now) = (Suggestions::default(), Instant::now());
        assert_eq!(after(&mut suggestions, &pro(&[]), "today", 3, now), None);
        let hint = after(&mut suggestions, &pro(&[]), "today", 1, now);
        assert_eq!(hint.as_deref(), Some("Also try !lgs"));
        assert_eq!(after(&mut suggestions, &pro(&[]), "ping", 12, now), None);
    }

    #[test]
    fn respects_the_settings() {
        let now = Instant::now();
        let off = pro(&[("commandSuggestions", Value::from(false))]);
        assert_eq!(after(&mut Suggestions::default(), &off, "today", 12, now), None);
        let no_lgs = pro(&[("commandLGS", Value::from(false))]);
        let hint = after(&mut Suggestions::default(), &no_lgs, "today", 4, now);
        assert_eq!(hint.as_deref(), Some("Also try !wl"));
    }

    #[test]
    fn does_not_repeat_itself_for_half_an_hour() {
        let (mut suggestions, now) = (Suggestions::default(), Instant::now());
        let no_wl = pro(&[("commandWL", Value::from(false))]);
        assert!(after(&mut suggestions, &no_wl, "today", 4, now).is_some());
        assert_eq!(after(&mut suggestions, &no_wl, "today", 4, now), None);
        assert!(after(&mut suggestions, &no_wl, "today", 4, now + REPEAT_AFTER).is_some());
    }

    #[test]
    fn suggests_only_what_every_viewer_may_use() {
        let shared: Value = serde_json::from_str(include_str!("../../data/commands.json")).unwrap();
        assert_eq!(serde_json::to_value(CLUSTERS).unwrap(), shared["clusters"]);
        for name in CLUSTERS.iter().copied().flatten() {
            let command = super::super::table::find(name).expect("a command");
            assert_eq!(command.role, Role::Viewer, "{name}");
        }
    }
}
