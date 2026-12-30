//! Skill descriptions and item names from `dotaconstants`. A test in `packages/dota` keeps the
//! files in step.
//!
//! Only a few chat commands need them, so they are parsed when asked for instead of being kept
//! in memory.

use serde_json::Value;

#[derive(Clone, Copy, Debug)]
pub enum SkillKind {
    Innate,
    Scepter,
    Shard,
}

#[derive(Debug, PartialEq)]
pub struct Skill {
    pub title: String,
    pub description: String,
}

/// The outer `None` means the hero is not in the data, the inner one that it has no such skill.
pub fn skill(hero_key: &str, kind: SkillKind) -> Option<Option<Skill>> {
    let heroes = parse(include_str!("../data/hero_skills.json"));
    let hero = heroes.iter().find(|hero| hero["hero"] == hero_key)?;
    let skill = match kind {
        SkillKind::Innate => &hero["innate"],
        SkillKind::Scepter => &hero["scepter"],
        SkillKind::Shard => &hero["shard"],
    };
    let text = |key: &str| Some(skill[key].as_str()?.to_owned());
    Some(
        text("title")
            .zip(text("description"))
            .map(|(title, description)| Skill { title, description }),
    )
}

pub struct Items(Vec<Value>);

impl Items {
    pub fn load() -> Self {
        Self(parse(include_str!("../data/items.json")))
    }

    /// `None` if there is no such item. Items without a name are called by their key.
    pub fn name_by_id(&self, id: u64) -> Option<&str> {
        let item = self.0.iter().find(|item| item["id"] == id)?;
        item["name"].as_str().or_else(|| item["key"].as_str())
    }

    /// The name for a key such as `blink`, or the key itself.
    pub fn name_by_key<'a>(&'a self, key: &'a str) -> &'a str {
        let item = self.0.iter().find(|item| item["key"] == key);
        item.and_then(|item| item["name"].as_str()).unwrap_or(key)
    }
}

fn parse(data: &str) -> Vec<Value> {
    serde_json::from_str(data).expect("valid game data")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_skills() {
        let innate = skill("npc_dota_hero_antimage", SkillKind::Innate).unwrap().unwrap();
        assert_eq!(innate.title, "Persecutor");
        assert_eq!(skill("npc_dota_hero_oracle", SkillKind::Scepter), Some(None));
        assert_eq!(skill("npc_dota_hero_nobody", SkillKind::Shard), None);
    }

    #[test]
    fn names_items() {
        let items = Items::load();
        assert_eq!(items.name_by_id(1), Some("Blink Dagger"));
        assert_eq!(items.name_by_id(0), Some("ability_base"));
        assert_eq!(items.name_by_id(999_999), None);
        assert_eq!(items.name_by_key("branches"), "Iron Branch");
        assert_eq!(items.name_by_key("brand_new"), "brand_new");
    }
}
