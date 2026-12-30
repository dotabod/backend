//! Matches the names of a strategy result with those of the draft of the same match:
//! `_align_players_with_draft` and `_refine_alignment_with_captains_and_leftovers`.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;

const MIN_RATIO: f64 = 0.7;

static ALNUM: LazyLock<Regex> = LazyLock::new(|| regex(r"[^\p{L}\p{N}]+"));
static LEADING_DIGIT: LazyLock<Regex> = LazyLock::new(|| regex(r"^\d"));

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the patterns are valid")
}

/// Maps letters that look alike in Latin and Cyrillic to one spelling.
fn skeleton(character: char, out: &mut String) {
    let text = match character {
        'а' | 'à' | 'á' | 'â' | 'ä' | 'å' => "a",
        'е' | 'ё' | 'è' | 'é' | 'ê' | 'ë' => "e",
        'о' | 'ò' | 'ó' | 'ô' | 'ö' => "o",
        'р' | 'п' => "p",
        'с' => "c",
        'х' => "x",
        'у' => "y",
        'к' => "k",
        'в' => "v",
        'м' => "m",
        'т' => "t",
        'н' => "n",
        'г' => "g",
        'і' | 'ї' | 'й' | 'и' => "i",
        'б' => "b",
        'д' => "d",
        'ж' => "zh",
        'з' => "z",
        'л' => "l",
        'ф' => "f",
        'ч' => "ch",
        'ш' | 'щ' => "sh",
        'ы' => "y",
        'э' => "e",
        'ю' => "yu",
        'я' => "ya",
        _ => return out.push(character),
    };
    out.push_str(text);
}

fn normalize(name: &str) -> String {
    let lower = name.nfkd().collect::<String>().to_lowercase();
    let mut mapped = String::new();
    for character in lower.trim().chars() {
        skeleton(character, &mut mapped);
    }
    ALNUM.replace_all(&mapped, "").into_owned()
}

/// The words of a name, so that "Team Liquid" still finds "Liquid Team".
fn tokens(name: &str) -> Vec<String> {
    name.split_whitespace().map(normalize).filter(|token| token.chars().count() >= 2).collect()
}

struct Name {
    raw: String,
    normal: String,
    tokens: Vec<String>,
}

impl Name {
    fn new(value: Option<&Value>) -> Self {
        let raw = value.and_then(Value::as_str).unwrap_or_default().to_owned();
        Self { normal: normalize(&raw), tokens: tokens(&raw), raw }
    }

    /// The share of the words of this name that are part of a word of `other`.
    fn overlap(&self, other: &Name) -> f64 {
        let mut words: Vec<&String> = self.tokens.iter().collect();
        words.sort_unstable();
        words.dedup();
        if words.is_empty() {
            return 0.0;
        }
        let found = words
            .iter()
            .filter(|word| other.tokens.iter().any(|token| token.contains(word.as_str())))
            .count();
        found as f64 / words.len() as f64
    }

    fn contains_or_is_in(&self, other: &Name) -> bool {
        other.normal.contains(&self.normal) || self.normal.contains(&other.normal)
    }

    fn number_bonus(&self, other: &Name) -> f64 {
        if LEADING_DIGIT.is_match(&self.raw) && LEADING_DIGIT.is_match(&other.raw) {
            0.05
        } else {
            0.0
        }
    }
}

/// The entries of a draft that still look for a player, and the players still without one.
struct Pairing {
    /// Player by draft index.
    mapping: BTreeMap<usize, usize>,
    draft: Vec<Name>,
    players: Vec<Name>,
    /// The order in which Python walks its sets of open entries, which decides ties.
    draft_order: Vec<usize>,
    player_order: Vec<usize>,
}

/// The order in which CPython walks a `set` that was filled with these ascending small numbers.
/// With fewer than five members, 8 and 9 can come before smaller ones.
fn set_order(values: impl Iterator<Item = usize>) -> Vec<usize> {
    let values: Vec<usize> = values.collect();
    // From five members on, the table has a slot of its own for every index.
    if values.len() >= 5 {
        return values;
    }
    let mut table = [None; 8];
    for value in values {
        let (mut slot, mut perturb) = (value % 8, value);
        while table[slot].is_some() {
            perturb >>= 5;
            slot = (slot * 5 + 1 + perturb) % 8;
        }
        table[slot] = Some(value);
    }
    table.into_iter().flatten().collect()
}

impl Pairing {
    fn taken(&self, player: usize) -> bool {
        self.mapping.values().any(|&taken| taken == player)
    }

    fn open_draft(&self) -> impl Iterator<Item = usize> + '_ {
        self.draft_order.iter().copied().filter(|di| !self.mapping.contains_key(di))
    }

    fn open_players(&self) -> impl Iterator<Item = usize> + '_ {
        self.player_order.iter().copied().filter(|&ci| !self.taken(ci))
    }

    /// Takes the draft entry `di` for the player with exactly this name, if one is left.
    fn match_exactly(&mut self, di: usize, name: &str) {
        let found = self.open_players().find(|&ci| self.players[ci].normal == name);
        if let Some(ci) = found.filter(|_| !name.is_empty()) {
            self.mapping.insert(di, ci);
        }
    }

    /// Assigns pairs from the best score down.
    fn assign(&mut self, score: impl Fn(&Name, &Name) -> Option<f64>) {
        let mut candidates = Vec::new();
        for di in self.open_draft() {
            for ci in self.open_players().filter(|&ci| !self.players[ci].normal.is_empty()) {
                if let Some(score) = score(&self.draft[di], &self.players[ci]) {
                    candidates.push((score, di, ci));
                }
            }
        }
        candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, di, ci) in candidates {
            if !self.mapping.contains_key(&di) && !self.taken(ci) {
                self.mapping.insert(di, ci);
            }
        }
    }
}

/// The score of a likely pair.
fn likely(draft: &Name, player: &Name) -> Option<f64> {
    let contained = draft.contains_or_is_in(player);
    let overlap = draft.overlap(player);
    let similarity = ratio(&draft.normal, &player.normal);
    let bonus = draft.number_bonus(player);
    let score = if contained {
        1.10
    } else if overlap >= 0.6 {
        1.00 + (overlap - 0.6) * 0.5
    } else {
        similarity
    };
    (contained || overlap >= 0.5 || similarity >= MIN_RATIO).then_some(score + bonus)
}

/// The score of any pair, for the names that are left at the end.
fn any(draft: &Name, player: &Name) -> Option<f64> {
    let overlap = draft.overlap(player);
    let score = if draft.contains_or_is_in(player) {
        1.10
    } else if overlap > 0.0 {
        0.9 + overlap * 0.2
    } else {
        ratio(&draft.normal, &player.normal)
    };
    Some(score + draft.number_bonus(player))
}

/// Gives players and heroes of `result` the `player_id` of the draft, and adds
/// `draft_alignment`. `draft` is the stored result of the draft.
pub fn apply(result: &mut Value, draft: &Value) {
    let Some(order) = draft.get("draft_player_order").and_then(Value::as_array) else {
        return;
    };
    if order.is_empty() {
        return;
    }
    let players: Vec<Value> =
        result.get("players").and_then(Value::as_array).cloned().unwrap_or_default();
    let draft_names: Vec<Name> = order.iter().map(|name| Name::new(Some(name))).collect();
    let mut pairing = Pairing {
        mapping: BTreeMap::new(),
        draft_order: set_order(
            (0..draft_names.len()).filter(|&di| !draft_names[di].normal.is_empty()),
        ),
        player_order: set_order(0..players.len()),
        draft: draft_names,
        players: players.iter().map(|player| Name::new(player.get("player_name"))).collect(),
    };
    let entries: Vec<usize> = pairing.open_draft().collect();
    for di in entries {
        let name = pairing.draft[di].normal.clone();
        pairing.match_exactly(di, &name);
    }
    pairing.assign(likely);
    // Python builds new sets of what is left, with their own order.
    let mut left: Vec<usize> = pairing.open_draft().collect();
    left.sort_unstable();
    pairing.draft_order = set_order(left.into_iter());
    let mut left: Vec<usize> = pairing.open_players().collect();
    left.sort_unstable();
    pairing.player_order = set_order(left.into_iter());

    // The captains are known by their place, whatever the draft strip says.
    let truthy = |captains: Option<&Value>| {
        captains.filter(|value| value.as_object().is_some_and(|map| !map.is_empty())).cloned()
    };
    let captains = truthy(draft.get("captains")).or_else(|| truthy(result.get("captains")));
    for (di, team) in [(0, "Radiant"), (1, "Dire")] {
        let name = captains.as_ref().and_then(|captains| captains.get(team)?.as_str());
        if let Some(name) = name.filter(|name| !name.is_empty()) {
            if pairing.open_draft().any(|open| open == di) {
                pairing.match_exactly(di, &normalize(name));
            }
        }
    }
    pairing.assign(any);

    let mut reordered = vec![Value::Null; order.len()];
    for (&di, &ci) in &pairing.mapping {
        for list in ["players", "heroes"] {
            let entry = result.get_mut(list).and_then(|list| list.get_mut(ci));
            if let Some(entry) = entry.and_then(Value::as_object_mut) {
                entry.insert("player_id".to_owned(), di.into());
            }
        }
        if let Some(player) = result.get("players").and_then(|players| players.get(ci)) {
            reordered[di] = player.clone();
        }
    }
    let mapping: serde_json::Map<String, Value> =
        pairing.mapping.iter().map(|(di, &ci)| (di.to_string(), ci.into())).collect();
    if let Some(result) = result.as_object_mut() {
        result.insert(
            "draft_alignment".to_owned(),
            json!({
                "mapping": mapping,
                "players_reordered": reordered,
                "draft_player_order": order,
            }),
        );
    }
}

/// `difflib.SequenceMatcher(None, a, b).ratio()`
pub fn ratio(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let total = a.len() + b.len();
    if total == 0 {
        return 1.0;
    }
    let mut positions: HashMap<char, Vec<usize>> = HashMap::new();
    for (index, &character) in b.iter().enumerate() {
        positions.entry(character).or_default().push(index);
    }
    // difflib ignores common characters when it looks for the start of a block in a long text.
    if b.len() >= 200 {
        let limit = b.len() / 100 + 1;
        positions.retain(|_, found| found.len() <= limit);
    }
    let mut matched = 0;
    let mut open = vec![(0, a.len(), 0, b.len())];
    while let Some((alo, ahi, blo, bhi)) = open.pop() {
        let (i, j, size) = longest_match(&a, &b, &positions, (alo, ahi), (blo, bhi));
        if size == 0 {
            continue;
        }
        matched += size;
        if alo < i && blo < j {
            open.push((alo, i, blo, j));
        }
        if i + size < ahi && j + size < bhi {
            open.push((i + size, ahi, j + size, bhi));
        }
    }
    2.0 * matched as f64 / total as f64
}

fn longest_match(
    a: &[char],
    b: &[char],
    positions: &HashMap<char, Vec<usize>>,
    (alo, ahi): (usize, usize),
    (blo, bhi): (usize, usize),
) -> (usize, usize, usize) {
    let (mut besti, mut bestj, mut size) = (alo, blo, 0);
    // The length of the block that ends at each position of `b`.
    let mut ending: HashMap<usize, usize> = HashMap::new();
    for (i, character) in a.iter().enumerate().take(ahi).skip(alo) {
        let mut next = HashMap::new();
        for &j in positions.get(character).map_or(&[][..], Vec::as_slice) {
            if j < blo {
                continue;
            }
            if j >= bhi {
                break;
            }
            let length = 1 + j.checked_sub(1).and_then(|j| ending.get(&j)).copied().unwrap_or(0);
            next.insert(j, length);
            if length > size {
                (besti, bestj, size) = (i + 1 - length, j + 1 - length, length);
            }
        }
        ending = next;
    }
    while besti > alo && bestj > blo && a[besti - 1] == b[bestj - 1] {
        (besti, bestj, size) = (besti - 1, bestj - 1, size + 1);
    }
    while besti + size < ahi && bestj + size < bhi && a[besti + size] == b[bestj + size] {
        size += 1;
    }
    (besti, bestj, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Cases {
        ratios: Vec<(String, String, f64)>,
        alignments: Vec<(Value, Value, Value)>,
    }

    #[test]
    fn matches_python() {
        let cases: Cases = serde_json::from_str(include_str!("../../data/align.json")).unwrap();
        for (a, b, expected) in cases.ratios {
            assert_eq!(ratio(&a, &b), expected, "{a:?} {b:?}");
        }
        for (mut result, draft, expected) in cases.alignments {
            let input = result.to_string();
            apply(&mut result, &draft);
            assert_eq!(result, expected, "{input} with {draft}");
        }
    }
}
