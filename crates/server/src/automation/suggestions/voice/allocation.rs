use std::collections::{BTreeMap, BTreeSet};

use super::VoiceGroup;

// Overlapping groups make this a constrained search. Bound both work and stack depth
// so a crowded document can still return its existing assignments promptly.
const SEARCH_BUDGET: usize = 4096;
const MAX_CHAIN: usize = 64;

/// The plan contains automatic choices only. Each domain already excludes narrator
/// and manual voices in the role's groups, as well as incompatible catalog voices.
pub(super) struct Allocation<'a> {
    groups: &'a [VoiceGroup],
    domains: BTreeMap<&'a str, Vec<&'a str>>,
    assigned: BTreeMap<&'a str, &'a str>,
}

impl<'a> Allocation<'a> {
    pub(super) fn new(groups: &'a [VoiceGroup]) -> Self {
        Self {
            groups,
            domains: BTreeMap::new(),
            assigned: BTreeMap::new(),
        }
    }

    pub(super) fn available(&self, role: &str, voice: &str) -> bool {
        !self
            .peers(role)
            .any(|other| self.voice(other) == Some(voice))
    }

    pub(super) fn add(&mut self, role: &'a str, candidates: Vec<&'a str>) {
        if let Some(&voice) = candidates.iter().find(|voice| self.available(role, voice)) {
            self.assigned.insert(role, voice);
        }
        self.domains.insert(role, candidates);
    }

    pub(super) fn voice(&self, role: &str) -> Option<&'a str> {
        self.assigned.get(role).copied()
    }

    fn peers<'r>(&'r self, role: &'r str) -> impl Iterator<Item = &'a str> + 'r {
        self.groups
            .iter()
            .filter(move |group| group.roles.contains(role))
            .flat_map(|group| group.roles.iter().map(String::as_str))
            .filter(move |other| *other != role)
    }

    pub(super) fn complete(&mut self) {
        let mut missing: Vec<_> = self
            .domains
            .iter()
            .filter(|(role, voices)| !voices.is_empty() && self.voice(role).is_none())
            .map(|(&role, voices)| (voices.len(), role))
            .collect();
        missing.sort_unstable();
        let mut budget = SEARCH_BUDGET;
        for (_, role) in missing {
            self.place(&mut vec![role], &mut BTreeSet::new(), &mut budget);
            if budget == 0 {
                break;
            }
        }
    }

    fn place(
        &mut self,
        pending: &mut Vec<&'a str>,
        placed: &mut BTreeSet<&'a str>,
        budget: &mut usize,
    ) -> bool {
        let Some(role) = pending.pop() else {
            return true;
        };
        if placed.len() < MAX_CHAIN {
            for index in 0..self.domains[role].len() {
                if *budget == 0 {
                    break;
                }
                *budget -= 1;
                let voice = self.domains[role][index];
                let displaced: BTreeSet<_> = self
                    .peers(role)
                    .filter(|other| self.voice(other) == Some(voice))
                    .collect();
                if !displaced.is_disjoint(placed) {
                    continue;
                }
                let checkpoint = pending.len();
                for &other in &displaced {
                    self.assigned.remove(other);
                    pending.push(other);
                }
                self.assigned.insert(role, voice);
                placed.insert(role);
                if self.place(pending, placed, budget) {
                    return true;
                }
                // A repair is committed only when every displaced role has a new voice.
                placed.remove(role);
                self.assigned.remove(role);
                self.assigned
                    .extend(displaced.into_iter().map(|other| (other, voice)));
                pending.truncate(checkpoint);
            }
        }
        pending.push(role);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(roles: &[&str]) -> VoiceGroup {
        VoiceGroup {
            roles: roles.iter().map(|role| (*role).to_owned()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn follows_a_displacement_chain_and_reuses_voices_in_other_groups() {
        let groups = [group(&["a", "b"]), group(&["a", "c"]), group(&["d"])];
        let mut plan = Allocation::new(&groups);
        plan.add("a", vec!["1", "2"]);
        plan.add("b", vec!["2", "3"]);
        plan.add("c", vec!["1"]);
        plan.add("d", vec!["1"]);
        plan.complete();
        assert_eq!(
            plan.assigned,
            BTreeMap::from([("a", "2"), ("b", "3"), ("c", "1"), ("d", "1")])
        );
    }

    #[test]
    fn restores_all_previous_choices_when_a_repair_fails() {
        let groups = [group(&["a", "b"]), group(&["a", "c"])];
        let mut plan = Allocation::new(&groups);
        plan.add("a", vec!["1", "2"]);
        plan.add("b", vec!["2"]);
        plan.add("c", vec!["1"]);
        plan.complete();
        assert_eq!(plan.assigned, BTreeMap::from([("a", "1"), ("b", "2")]));
    }
}
