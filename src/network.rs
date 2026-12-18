use std::collections::{BTreeSet, HashMap};
use std::ops::Range;

use nostr_sdk::prelude::*;

/// Who engaged with whose work, across every list. Engagement carries trust one way, from
/// the key that engages to the author: the network is every key the seeds reach that way,
/// and an author's own group is what they reach only through that author.
pub struct Network {
    positions: HashMap<PublicKey, usize>,
    graph: Graph,
}

impl Network {
    /// Each tie names the key that engaged, then the author of the work.
    pub fn new(seeds: &[PublicKey], ties: impl IntoIterator<Item = [PublicKey; 2]>) -> Self {
        let mut positions = HashMap::new();
        let mut position = |key: PublicKey| {
            let next = positions.len();
            *positions.entry(key).or_insert(next)
        };
        let seeds: Vec<usize> = seeds.iter().copied().map(&mut position).collect();
        let ties: Vec<[usize; 2]> = ties.into_iter().map(|tie| tie.map(&mut position)).collect();

        let mut engaged_with = vec![BTreeSet::new(); positions.len()];
        for [engager, author] in ties {
            engaged_with[engager].insert(author);
        }
        let engaged_with: Vec<Vec<usize>> = engaged_with
            .into_iter()
            .map(|authors| authors.into_iter().collect())
            .collect();

        Self {
            positions,
            graph: Graph::new(&engaged_with, &seeds),
        }
    }

    /// Whether the seeds still reach `engager` once `author` is taken out.
    pub fn outside(&self, author: &PublicKey, engager: &PublicKey) -> bool {
        match (self.positions.get(author), self.positions.get(engager)) {
            (Some(&author), Some(&engager)) => self.graph.outside(author, engager),
            (None, Some(&engager)) => self.graph.in_network(engager),
            _ => false,
        }
    }
}

struct Graph {
    /// Per node, itself and what the seeds reach only through it, as a range of places in
    /// a walk of the network. Empty for a node the seeds do not reach.
    own: Vec<Range<usize>>,
}

impl Graph {
    fn new(next: &[Vec<usize>], seeds: &[usize]) -> Self {
        const UNSET: usize = usize::MAX;
        let count = next.len();
        // A node above the seeds, so that the network is all that one node reaches.
        let root = count;
        let next = |node: usize| match node == root {
            true => seeds,
            false => next[node].as_slice(),
        };

        let mut left = vec![UNSET; count + 1];
        let mut walk = Vec::new();
        let mut seen = vec![false; count + 1];
        seen[root] = true;
        let mut path = vec![(root, 0)];
        while let Some((node, at)) = path.last_mut() {
            let node = *node;
            if let Some(&to) = next(node).get(*at) {
                *at += 1;
                if !seen[to] {
                    seen[to] = true;
                    path.push((to, 0));
                }
                continue;
            }
            path.pop();
            left[node] = walk.len();
            walk.push(node);
        }
        let mut previous = vec![Vec::new(); count + 1];
        for &node in &walk {
            for &to in next(node) {
                previous[to].push(node);
            }
        }

        // Cooper, Harvey and Kennedy, "A Simple, Fast Dominance Algorithm": `above` ends as
        // the closest node that every path from the seeds goes through.
        let mut above = vec![UNSET; count + 1];
        above[root] = root;
        let mut changed = true;
        while changed {
            changed = false;
            for &node in walk.iter().rev().skip(1) {
                let mut placed = previous[node].iter().filter(|from| above[**from] != UNSET);
                let first = *placed.next().expect("the walk came from a placed node");
                let closest = placed.fold(first, |mut a, &(mut b)| {
                    while a != b {
                        while left[a] < left[b] {
                            a = above[a];
                        }
                        while left[b] < left[a] {
                            b = above[b];
                        }
                    }
                    a
                });
                if above[node] != closest {
                    above[node] = closest;
                    changed = true;
                }
            }
        }

        // A node is left after all that hangs below it, and before the node above it.
        let mut size = vec![1; count + 1];
        for &node in walk.iter().take(walk.len() - 1) {
            size[above[node]] += size[node];
        }
        let mut own = vec![0..0; count + 1];
        let mut free = vec![0; count + 1];
        own[root] = 0..size[root];
        free[root] = 1;
        for &node in walk.iter().rev().skip(1) {
            let start = free[above[node]];
            free[above[node]] += size[node];
            free[node] = start + 1;
            own[node] = start..start + size[node];
        }
        own.truncate(count);

        Self { own }
    }

    fn in_network(&self, node: usize) -> bool {
        !self.own[node].is_empty()
    }

    fn outside(&self, node: usize, other: usize) -> bool {
        self.in_network(other) && !self.own[node].contains(&self.own[other].start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(count: usize, seeds: &[usize], ties: &[[usize; 2]]) -> (Vec<Vec<usize>>, Graph) {
        let mut next = vec![BTreeSet::new(); count];
        for &[engager, author] in ties {
            next[engager].insert(author);
        }
        let next: Vec<Vec<usize>> = next
            .into_iter()
            .map(|nodes| nodes.into_iter().collect())
            .collect();
        let graph = Graph::new(&next, seeds);
        (next, graph)
    }

    /// The definition, spelled out: remove `node`, and see whether the seeds reach `other`.
    fn outside_by_definition(
        next: &[Vec<usize>],
        seeds: &[usize],
        node: usize,
        other: usize,
    ) -> bool {
        let mut reached = vec![false; next.len()];
        let mut todo: Vec<usize> = seeds.iter().copied().filter(|seed| *seed != node).collect();
        while let Some(at) = todo.pop() {
            if !std::mem::replace(&mut reached[at], true) {
                todo.extend(next[at].iter().filter(|to| **to != node));
            }
        }
        reached[other]
    }

    #[test]
    fn keeps_out_a_key_that_only_engages_and_the_own_group_of_an_author() {
        // 0 is the seed. It engaged with 1 and 2, who engaged with 3, who engaged with 4,
        // who engaged back. 5 engaged with 1 and 6 without anyone engaging with it, and
        // 7 and 8 only know each other.
        let network = [[0, 1], [0, 2], [1, 3], [2, 3], [3, 4], [4, 3]];
        let puppet = [[5, 1], [5, 6]];
        let closed = [[7, 8], [8, 7]];
        let (_, graph) = graph(9, &[0], &[network.as_slice(), &puppet, &closed].concat());

        assert!(graph.outside(1, 0));
        assert!(graph.outside(3, 1));
        assert!(graph.outside(3, 2));
        assert!(graph.outside(4, 3));
        // 3 alone holds 4 to the network: for 3 it is its own group.
        assert!(!graph.outside(3, 4));
        // Engaging with 1 did not bring 5 into the network, so it brings no one in.
        assert!(!graph.in_network(5));
        assert!(!graph.outside(6, 5));
        assert!(!graph.outside(1, 5));
        assert!(!graph.outside(7, 8));
    }

    #[test]
    fn counts_no_one_for_the_only_seed() {
        let (_, alone) = graph(2, &[0], &[[0, 1], [1, 0]]);
        assert!(!alone.outside(0, 1));
        let (_, both) = graph(3, &[0, 2], &[[0, 1], [1, 0], [2, 1]]);
        assert!(both.outside(0, 1));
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

        for _ in 0..2000 {
            let count = 2 + random(12);
            let seeds: Vec<usize> = (0..random(4)).map(|_| random(count)).collect();
            let ties: Vec<[usize; 2]> = (0..random(3 * count))
                .map(|_| [random(count), random(count)])
                .filter(|[a, b]| a != b)
                .collect();
            let (next, graph) = graph(count, &seeds, &ties);
            for node in 0..count {
                for other in (0..count).filter(|other| *other != node) {
                    assert_eq!(
                        graph.outside(node, other),
                        outside_by_definition(&next, &seeds, node, other),
                        "{node} and {other} with seeds {seeds:?} in {ties:?}"
                    );
                }
            }
        }
    }
}
