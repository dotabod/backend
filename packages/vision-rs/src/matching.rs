//! Choosing a hero for every slot from the portraits that match it.

use crate::Team;

/// A portrait that matches a slot.
#[derive(Debug, Clone, Copy)]
pub struct Candidate {
    /// The index of the portrait among the templates.
    pub portrait: usize,
    pub score: f64,
}

/// A slot of the top bar.
pub type Slot = (Team, u8);

pub fn slot(index: usize) -> Slot {
    let team = if index < 5 { Team::Radiant } else { Team::Dire };
    (team, (index % 5) as u8)
}

/// The best `count` candidates. On equal scores the earlier portrait stays first.
pub fn best(mut candidates: Vec<Candidate>, count: usize) -> Vec<Candidate> {
    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
    candidates.truncate(count);
    candidates
}

/// `resolve_hero_duplicates`: the surest slots choose first, and a slot takes its next
/// candidate if `key` says its hero is taken. Returns the chosen ones by slot.
pub fn without_duplicates<K: PartialEq>(
    slots: &[Vec<Candidate>],
    key: impl Fn(Candidate) -> K,
) -> Vec<(usize, Candidate)> {
    let mut order: Vec<usize> = (0..slots.len()).filter(|&i| !slots[i].is_empty()).collect();
    order.sort_by(|&a, &b| slots[b][0].score.total_cmp(&slots[a][0].score));
    let mut taken: Vec<K> = Vec::new();
    let mut chosen = Vec::new();
    for index in order {
        if let Some(&candidate) = slots[index].iter().find(|&&c| !taken.contains(&key(c))) {
            taken.push(key(candidate));
            chosen.push((index, candidate));
        }
    }
    chosen.sort_by_key(|&(index, _)| index);
    chosen
}
