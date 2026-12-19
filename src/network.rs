use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, VecDeque};

use nostr_sdk::prelude::*;

use crate::exclusions::Exclusions;

/// The seeds and the keys on the lists. Only their engagement counts, and it carries trust
/// one way, from the key that engages to the author. Reports add no one to it: they cost
/// nothing.
pub struct Network {
    /// The keys of the network, and those that it is one engagement or more away from.
    positions: HashMap<PublicKey, usize>,
    graph: Graph,
    /// Keys whose engagement counts for no one, wherever they stand.
    unheard: BTreeSet<PublicKey>,
    /// How many independent keys it took to get in.
    least: usize,
}

/// What the keys that engaged with an author are worth.
#[derive(Default)]
pub struct Support {
    /// The engagers that the seeds still reach once the author is taken out.
    pub counted: BTreeSet<PublicKey>,
    /// How many of them the seeds reach by chains of engagement that share no key, counted
    /// up to what was asked for.
    pub independent: usize,
}

impl Network {
    /// Each tie names the key that engaged, then the author of the work. An author gets in
    /// once `least` independent keys of the network engaged with it.
    pub fn new(
        seeds: &[PublicKey],
        ties: impl IntoIterator<Item = [PublicKey; 2]>,
        exclusions: &Exclusions,
        least: usize,
    ) -> Self {
        let unheard: BTreeSet<PublicKey> = exclusions
            .keys
            .union(&exclusions.engagement)
            .copied()
            .collect();
        let mut engaged_with: HashMap<PublicKey, BTreeSet<PublicKey>> = HashMap::new();
        for [engager, author] in ties {
            if !unheard.contains(&engager) && !exclusions.keys.contains(&author) {
                engaged_with.entry(engager).or_default().insert(author);
            }
        }

        let seeds = seeds.iter().filter(|seed| !exclusions.keys.contains(seed));
        let seeds: BTreeSet<PublicKey> = seeds.copied().collect();
        let mut positions = HashMap::new();
        let mut keys = Vec::new();
        let mut todo: Vec<PublicKey> = seeds.iter().copied().collect();
        while let Some(key) = todo.pop() {
            if let Entry::Vacant(position) = positions.entry(key) {
                position.insert(keys.len());
                keys.push(key);
                todo.extend(engaged_with.get(&key).into_iter().flatten());
            }
        }

        let authors = |key| engaged_with.get(key).into_iter().flatten();
        let mut graph = Graph {
            next: keys
                .iter()
                .map(|key| authors(key).map(|author| positions[author]).collect())
                .collect(),
            seeds: seeds.iter().map(|seed| positions[seed]).collect(),
            inside: keys.iter().map(|key| seeds.contains(key)).collect(),
        };
        graph.let_in(least);
        Self {
            positions,
            graph,
            unheard,
            least,
        }
    }

    pub fn keys(&self) -> impl Iterator<Item = &PublicKey> {
        let inside = |at: &usize| self.graph.inside[*at];
        let keys = self.positions.iter().filter(move |(_, at)| inside(at));
        keys.map(|(key, _)| key)
    }

    pub fn contains(&self, key: &PublicKey) -> bool {
        self.positions
            .get(key)
            .is_some_and(|at| self.graph.inside[*at])
    }

    /// Whether the engagement of `key` counts for someone: it belongs to the network and
    /// was not silenced by hand.
    pub fn hears(&self, key: &PublicKey) -> bool {
        self.contains(key) && !self.unheard.contains(key)
    }

    /// Sorts the keys that engaged with `author`, or that vouch for it in another way, and
    /// counts up to `most` independent ones.
    pub fn support(
        &self,
        author: &PublicKey,
        engagers: &BTreeSet<PublicKey>,
        most: usize,
    ) -> Support {
        let heard: Vec<(PublicKey, usize)> = engagers
            .iter()
            .filter(|key| self.hears(key))
            .map(|key| (*key, self.positions[key]))
            .collect();
        if heard.is_empty() {
            return Support::default();
        }
        if most <= self.least && !self.contains(author) {
            // No chain goes through a key outside the network. Taking out fewer than `least`
            // keys cuts no other key from the seeds, so any `least` of them are independent.
            return Support {
                independent: heard.len().min(most),
                counted: heard.into_iter().map(|(key, _)| key).collect(),
            };
        }

        let without = self.positions.get(author).copied().unwrap_or(NONE);
        let reached = self.graph.reached(without);
        let mut ends = vec![false; reached.len()];
        let mut counted = BTreeSet::new();
        for (key, at) in heard {
            if reached[at] {
                ends[at] = true;
                counted.insert(key);
            }
        }
        Support {
            counted,
            independent: self.graph.independent(without, &ends, most),
        }
    }
}

const NONE: usize = usize::MAX;
/// In place of a key, on a chain: the seeds' side before its first key, the author's side
/// after its last.
const START: usize = usize::MAX - 1;
const END: usize = usize::MAX - 2;

struct Graph {
    /// Per key, the authors whose work it engaged with.
    next: Vec<Vec<usize>>,
    seeds: Vec<usize>,
    /// Per key, whether it is part of the network: chains only go through such keys.
    inside: Vec<bool>,
}

impl Graph {
    /// Lets in every key that `least` independent keys inside engaged with, until no other
    /// key earns it. The order does not matter: a key that gets in only adds chains.
    fn let_in(&mut self, least: usize) {
        let mut engagers = vec![Vec::new(); self.next.len()];
        for (key, authors) in self.next.iter().enumerate() {
            for &author in authors {
                engagers[author].push(key);
            }
        }
        loop {
            let earned = |key: &usize| {
                let mut ends = vec![false; self.next.len()];
                let heard = engagers[*key].iter().filter(|key| self.inside[**key]);
                let heard = heard.map(|key| ends[*key] = true).count();
                heard >= least && self.independent(*key, &ends, least) >= least
            };
            let outside = (0..self.next.len()).filter(|key| !self.inside[*key]);
            let earned: Vec<usize> = outside.filter(earned).collect();
            if earned.is_empty() {
                return;
            }
            for key in earned {
                self.inside[key] = true;
            }
        }
    }

    /// The keys that the seeds reach without going through `without`.
    fn reached(&self, without: usize) -> Vec<bool> {
        let mut reached = vec![false; self.next.len()];
        let mut todo = self.seeds.clone();
        while let Some(key) = todo.pop() {
            let open = key != without && self.inside[key];
            if open && !std::mem::replace(&mut reached[key], true) {
                todo.extend(&self.next[key]);
            }
        }
        reached
    }

    /// How many chains of engagement go from the seeds to a key of `ends` each, without
    /// sharing a key or going through `without`, counted up to `most`. By Menger's theorem
    /// it is also how many keys must be taken out to cut the seeds from all of `ends`.
    fn independent(&self, without: usize, ends: &[bool], most: usize) -> usize {
        let mut chains = Chains {
            graph: self,
            without,
            before: vec![NONE; self.next.len()],
            after: vec![NONE; self.next.len()],
        };
        let mut found = 0;
        while found < most && chains.grow(ends) {
            found += 1;
        }
        found
    }
}

/// Chains that share no key, grown one at a time: a maximum flow where one unit goes
/// through each key (Ford and Fulkerson).
struct Chains<'a> {
    graph: &'a Graph,
    without: usize,
    /// Per key on a chain, the key that comes before it and the one that comes after.
    before: Vec<usize>,
    after: Vec<usize>,
}

impl Chains<'_> {
    /// Finds one more chain, rerouting the others where it has to.
    fn grow(&mut self, ends: &[bool]) -> bool {
        let count = self.graph.next.len();
        // The search goes through two places per key: arriving at it, then leaving it.
        let (arriving, leaving) = (|key: usize| 2 * key, |key: usize| 2 * key + 1);
        let seeds = 2 * count;
        let mut from = vec![NONE; 2 * count];
        let mut todo = VecDeque::new();
        for &seed in &self.graph.seeds {
            let free = seed != self.without && self.before[seed] != START;
            if free && from[arriving(seed)] == NONE {
                from[arriving(seed)] = seeds;
                todo.push_back(arriving(seed));
            }
        }

        let mut last = NONE;
        while let Some(place) = todo.pop_front() {
            let key = place / 2;
            let mut go = |to: usize| {
                if from[to] == NONE {
                    from[to] = place;
                    todo.push_back(to);
                }
            };
            if place == arriving(key) {
                match self.before[key] {
                    NONE => go(leaving(key)),
                    START => {}
                    // The key is on a chain already: this one can only take its place there.
                    taken_from => go(leaving(taken_from)),
                }
                continue;
            }
            if ends[key] && self.after[key] != END {
                last = place;
                break;
            }
            for &to in &self.graph.next[key] {
                let open = to != self.without && self.graph.inside[to];
                if open && self.before[to] != key {
                    go(arriving(to));
                }
            }
            if self.before[key] != NONE {
                go(arriving(key));
            }
        }
        if last == NONE {
            return false;
        }

        let mut path = vec![last];
        while from[path[path.len() - 1]] != seeds {
            path.push(from[path[path.len() - 1]]);
        }
        path.reverse();
        let ties = |forward: bool| {
            let steps = path.windows(2).map(|step| (step[0], step[1]));
            steps.filter(move |(a, b)| a / 2 != b / 2 && (a % 2 == 1) == forward)
        };
        // A key that changes chain loses its old neighbours before it gets the new ones.
        for (arrived, left) in ties(false) {
            self.before[arrived / 2] = NONE;
            self.after[left / 2] = NONE;
        }
        self.before[path[0] / 2] = START;
        for (left, arrived) in ties(true) {
            self.after[left / 2] = arrived / 2;
            self.before[arrived / 2] = left / 2;
        }
        self.after[last / 2] = END;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(count: usize, seeds: &[usize], ties: &[[usize; 2]]) -> Graph {
        let mut next = vec![BTreeSet::new(); count];
        for &[engager, author] in ties {
            next[engager].insert(author);
        }
        Graph {
            next: next
                .into_iter()
                .map(|nodes| nodes.into_iter().collect())
                .collect(),
            seeds: seeds.to_vec(),
            inside: vec![true; count],
        }
    }

    /// The keys that engaged with `author`, as `Network::support` marks the ones that count.
    fn ends(graph: &Graph, author: usize) -> Vec<bool> {
        let reached = graph.reached(author);
        (0..graph.next.len())
            .map(|key| reached[key] && graph.next[key].contains(&author))
            .collect()
    }

    fn independent(graph: &Graph, author: usize, most: usize) -> usize {
        graph.independent(author, &ends(graph, author), most)
    }

    /// The definition, spelled out: how many keys to take out, on top of the author, before
    /// the seeds reach none of the keys that engaged with it. Counted up to 3.
    fn cut_by_definition(graph: &Graph, author: usize) -> usize {
        let count = graph.next.len();
        let ends = ends(graph, author);
        let cut_off = |removed: &[usize]| {
            let mut reached = vec![false; count];
            let mut todo = graph.seeds.clone();
            while let Some(at) = todo.pop() {
                if at != author
                    && !removed.contains(&at)
                    && !std::mem::replace(&mut reached[at], true)
                {
                    todo.extend(&graph.next[at]);
                }
            }
            (0..count).all(|key| !(ends[key] && reached[key]))
        };
        if cut_off(&[]) {
            return 0;
        }
        if (0..count).any(|a| cut_off(&[a])) {
            return 1;
        }
        if (0..count).any(|a| (0..a).any(|b| cut_off(&[a, b]))) {
            return 2;
        }
        3
    }

    #[test]
    fn keeps_out_a_key_that_only_engages_and_the_own_group_of_an_author() {
        // 0 is the seed. It engaged with 1 and 2, who engaged with 3, who engaged with 4,
        // who engaged back. 5 engaged with 1 and 6 without anyone engaging with it, and
        // 7 and 8 only know each other.
        let network = [[0, 1], [0, 2], [1, 3], [2, 3], [3, 4], [4, 3]];
        let puppet = [[5, 1], [5, 6]];
        let closed = [[7, 8], [8, 7]];
        let graph = graph(9, &[0], &[network.as_slice(), &puppet, &closed].concat());

        assert_eq!(independent(&graph, 1, 2), 1);
        // 1 and 2 both count for 3, but every chain to them starts at the only seed.
        assert_eq!(
            ends(&graph, 3),
            [false, true, true, false, false, false, false, false, false]
        );
        assert_eq!(independent(&graph, 3, 2), 1);
        assert_eq!(independent(&graph, 4, 2), 1);
        // Engaging with 1 did not bring 5 into the network, so it brings no one in.
        assert!(!graph.reached(NONE)[5]);
        assert_eq!(independent(&graph, 6, 2), 0);
        assert_eq!(independent(&graph, 7, 2), 0);
    }

    #[test]
    fn counts_as_one_the_keys_that_hang_on_the_same_key() {
        // 0 and 1 are the seeds, and both engaged with 2. Only 2 engaged with 3 and 4,
        // who both engaged with 5. 0 and 3 engaged with 6.
        let ties = [
            [0, 2],
            [1, 2],
            [2, 3],
            [2, 4],
            [3, 5],
            [4, 5],
            [0, 6],
            [3, 6],
        ];
        let graph = graph(7, &[0, 1], &ties);

        assert_eq!(independent(&graph, 2, 3), 2);
        assert_eq!(independent(&graph, 5, 2), 1);
        // One chain is the seed 0 alone, the other goes from the seed 1 through 2 and 3.
        assert_eq!(independent(&graph, 6, 2), 2);
    }

    #[test]
    fn reroutes_a_chain_that_stands_in_the_way_of_a_second_one() {
        // The seed 0 engaged with 2 and 3, the seed 1 only with 2. 2 engaged with 4 and 3
        // with 5, who both engaged with 6. The first chain found goes through 0, 2 and 4,
        // which leaves the seed 1 no way to 6 until that chain moves to 3 and 5.
        let ties = [[0, 2], [0, 3], [1, 2], [2, 4], [3, 5], [4, 6], [5, 6]];
        let graph = graph(7, &[0, 1], &ties);
        assert_eq!(independent(&graph, 6, 1), 1);
        assert_eq!(independent(&graph, 6, 3), 2);
    }

    #[test]
    fn agrees_with_the_definition_on_random_graphs() {
        let mut seed: u64 = 7;
        let mut random = |below: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % below
        };

        for _ in 0..3000 {
            let count = 2 + random(10);
            let mut seeds: Vec<usize> = (0..random(4)).map(|_| random(count)).collect();
            seeds.sort();
            seeds.dedup();
            let ties: Vec<[usize; 2]> = (0..random(4 * count))
                .map(|_| [random(count), random(count)])
                .filter(|[a, b]| a != b)
                .collect();
            let graph = graph(count, &seeds, &ties);
            for author in 0..count {
                assert_eq!(
                    independent(&graph, author, 3),
                    cut_by_definition(&graph, author),
                    "{author} with seeds {seeds:?} in {ties:?}"
                );
            }
        }
    }

    #[test]
    fn any_keys_that_got_in_are_independent_for_a_key_outside() {
        let mut seed: u64 = 11;
        let mut random = |below: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % below
        };

        for _ in 0..3000 {
            let (count, least) = (4 + random(10), 1 + random(3));
            let seeds: BTreeSet<usize> = (0..1 + random(4)).map(|_| random(count)).collect();
            let seeds: Vec<usize> = seeds.into_iter().collect();
            let ties: Vec<[usize; 2]> = (0..random(6 * count))
                .map(|_| [random(count), random(count)])
                .filter(|[a, b]| a != b)
                .collect();
            let mut graph = graph(count, &seeds, &ties);
            graph.inside = (0..count).map(|key| seeds.contains(&key)).collect();
            graph.let_in(least);

            let ends: Vec<bool> = (0..count)
                .map(|key| graph.inside[key] && random(2) == 0)
                .collect();
            let vouching = ends.iter().filter(|end| **end).count();
            assert_eq!(
                graph.independent(NONE, &ends, least),
                vouching.min(least),
                "{ends:?} with seeds {seeds:?} in {ties:?}"
            );
        }
    }

    #[test]
    fn lets_in_a_key_once_enough_keys_already_inside_engaged_with_it() {
        let [seed, other_seed, ann, bob, carl, fan, dora] =
            std::array::from_fn(|_| Keys::generate().public_key());
        let ties = [
            [seed, ann],
            [other_seed, ann],
            // Ann has to get in before Bob does, and Bob before Carl does.
            [ann, bob],
            [other_seed, bob],
            [bob, carl],
            [seed, carl],
            // One key is not enough, so the fan does not count for Dora.
            [ann, fan],
            [fan, dora],
            [bob, dora],
        ];
        let inside = |least| {
            let network = Network::new(&[seed, other_seed], ties, &Exclusions::default(), least);
            network.keys().copied().collect::<BTreeSet<_>>()
        };
        let mut listed = BTreeSet::from([seed, other_seed, ann, bob, carl]);
        assert_eq!(inside(2), listed);
        listed.extend([fan, dora]);
        assert_eq!(inside(1), listed);
    }

    #[test]
    fn takes_out_an_excluded_key_with_all_that_hangs_on_it() {
        let [seed, other_seed, ann, bob, seller, bought] =
            std::array::from_fn(|_| Keys::generate().public_key());
        let ties = [
            [seed, ann],
            [other_seed, ann],
            [seed, seller],
            [other_seed, seller],
            [ann, bob],
            [seller, bob],
            [seller, bought],
        ];
        let engagers = |author: PublicKey| -> BTreeSet<PublicKey> {
            let engaged = ties.iter().filter(|tie| tie[1] == author);
            engaged.map(|tie| tie[0]).collect()
        };
        let support = |exclusions: &Exclusions, author: PublicKey| {
            let network = Network::new(&[seed, other_seed], ties, exclusions, 2);
            network.support(&author, &engagers(author), 2)
        };

        let none = Exclusions::default();
        assert_eq!(support(&none, bob).independent, 2);
        assert_eq!(support(&none, bought).counted, BTreeSet::from([seller]));

        // The seller keeps the two seeds behind it, and no longer counts for anyone.
        let mut unheard = Exclusions::default();
        unheard.engagement.insert(seller);
        assert_eq!(support(&unheard, seller).independent, 2);
        assert_eq!(support(&unheard, bob).counted, BTreeSet::from([ann]));
        assert_eq!(support(&unheard, bob).independent, 1);
        assert!(support(&unheard, bought).counted.is_empty());

        let mut out = Exclusions::default();
        out.keys.insert(ann);
        assert_eq!(support(&out, bob).counted, BTreeSet::from([seller]));
        out.keys.insert(seed);
        assert_eq!(support(&out, seller).independent, 1);
    }
}
