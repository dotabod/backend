//! Hero names, aliases and links. Port of `heroes.ts` and `get-hero.ts`. A test in
//! `packages/dota` keeps `data/heroes.json` in step.

use std::borrow::Cow;
use std::sync::LazyLock;

use serde_json::Value;

const HERO_PREFIX: &str = "npc_dota_hero_";
const UNKNOWN_HERO: &str = "Unknown Hero";
/// Dota's slot colors. Only trust one when the real hero is unknown, because Dota shuffles
/// the player IDs in events, mostly in high-MMR games.
pub const COLORS: [&str; 10] =
    ["Blue", "Teal", "Purple", "Yellow", "Orange", "Pink", "Olive", "Cyan", "Green", "Brown"];

#[derive(Debug, PartialEq)]
pub struct Hero {
    pub id: u32,
    pub key: String,
    pub name: String,
    aliases: Vec<String>,
}

static HEROES: LazyLock<Vec<Hero>> = LazyLock::new(|| {
    let data: Value =
        serde_json::from_str(include_str!("../data/heroes.json")).expect("valid hero data");
    data.as_array().expect("a list of heroes").iter().map(read_hero).collect()
});

fn read_hero(hero: &Value) -> Hero {
    let text = |key: &str| hero[key].as_str().expect("hero text").to_owned();
    let aliases = hero["alias"].as_array().expect("a list of aliases");
    Hero {
        id: hero["id"].as_u64().and_then(|id| id.try_into().ok()).expect("a hero ID"),
        key: text("key"),
        name: text("localized_name"),
        aliases: aliases.iter().filter_map(Value::as_str).map(letters).collect(),
    }
}

pub fn by_id(id: u32) -> Option<&'static Hero> {
    HEROES.iter().find(|hero| hero.id == id)
}

/// The ID for an internal name such as `npc_dota_hero_lion`.
pub fn id_by_key(key: &str) -> Option<u32> {
    HEROES.iter().find(|hero| hero.key == key).map(|hero| hero.id)
}

/// The hero's name, or the color of `slot` when the hero is unknown.
pub fn name_or_color(id: u32, slot: Option<usize>) -> Option<&'static str> {
    match (by_id(id), slot) {
        (Some(hero), _) => Some(&hero.name),
        (None, Some(slot)) => COLORS.get(slot).copied(),
        (None, None) => Some("Unknown"),
    }
}

/// The display name for an internal name such as `npc_dota_hero_lion`. Heroes newer than the
/// data get a name made from the internal one, so bets keep working on release day.
pub fn display_name(key: &str) -> Option<Cow<'static, str>> {
    if key.len() < 3 {
        return None;
    }
    if let Some(hero) = HEROES.iter().find(|hero| hero.key == key) {
        return Some(Cow::Borrowed(&hero.name));
    }
    let slug = key.strip_prefix(HERO_PREFIX).filter(|slug| {
        slug.starts_with(|first: char| first.is_ascii_lowercase())
            && slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    });
    let Some(slug) = slug else {
        return Some(Cow::Borrowed(UNKNOWN_HERO));
    };
    let words: Vec<_> = slug
        .split('_')
        .filter(|word| !word.is_empty())
        .map(|word| word[..1].to_ascii_uppercase() + &word[1..])
        .collect();
    Some(Cow::Owned(words.join(" ")))
}

/// Finds a hero by what a viewer typed: an alias first, then part of the name. With two or
/// more heroes in `in_match`, only those are searched.
pub fn by_name(typed: &str, in_match: &[u32]) -> Option<&'static Hero> {
    let typed = letters(typed);
    if typed.is_empty() {
        return None;
    }
    let limited = in_match.iter().filter(|id| **id != 0).count() > 1;
    let candidates = || HEROES.iter().filter(|hero| !limited || in_match.contains(&hero.id));
    candidates()
        .find(|hero| hero.aliases.contains(&typed))
        .or_else(|| candidates().find(|hero| letters(&hero.name).contains(&typed)))
}

fn letters(text: &str) -> String {
    text.chars().filter(char::is_ascii_alphabetic).map(|c| c.to_ascii_lowercase()).collect()
}

/// Adds the hero's page on dota2.com to a reply.
pub fn with_link(text: &str, id: u32) -> String {
    let Some(hero) = by_id(id) else {
        return text.to_owned();
    };
    // The site renamed this hero. The data still has the old name.
    let slug = if hero.key == "npc_dota_hero_obsidian_destroyer" {
        "outworlddestroyer".to_owned()
    } else {
        hero.name.to_lowercase().replace(' ', "")
    };
    format!("{text} · dota2.com/hero/{slug}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_from_hero_to_color_to_unknown() {
        assert_eq!(name_or_color(1, Some(0)), Some("Anti-Mage"));
        assert_eq!(name_or_color(0, Some(9)), Some("Brown"));
        assert_eq!(name_or_color(99_999, Some(1)), Some("Teal"));
        assert_eq!(name_or_color(0, None), Some("Unknown"));
        assert_eq!(name_or_color(0, Some(10)), None);
    }

    #[test]
    fn names_heroes_that_are_not_in_the_data() {
        assert_eq!(display_name("npc_dota_hero_nevermore").unwrap(), "Shadow Fiend");
        assert_eq!(display_name("npc_dota_hero_brand_new").unwrap(), "Brand New");
        assert_eq!(display_name("npc_dota_hero_<b>").unwrap(), UNKNOWN_HERO);
        assert_eq!(display_name("creep").unwrap(), UNKNOWN_HERO);
        assert_eq!(display_name(""), None);
    }

    #[test]
    fn finds_heroes_by_alias_then_name() {
        let find = |typed, in_match: &[u32]| by_name(typed, in_match).map(|hero| &*hero.name);
        assert_eq!(find("AM", &[]), Some("Anti-Mage"));
        assert_eq!(find("natures prophet!", &[]), Some("Nature's Prophet"));
        assert_eq!(find("ayaya", &[]), Some("Marci"));
        assert_eq!(find("5", &[]), None);
        assert_eq!(find("am", &[2, 3]), None);
        assert_eq!(find("am", &[2, 0]), Some("Anti-Mage"));
    }

    #[test]
    fn links_to_the_hero_page() {
        assert_eq!(with_link("Hi", 1), "Hi · dota2.com/hero/anti-mage");
        assert_eq!(with_link("Hi", 76), "Hi · dota2.com/hero/outworlddestroyer");
        assert_eq!(with_link("Hi", 0), "Hi");
    }
}
