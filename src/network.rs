use std::collections::{BTreeSet, HashMap};
use std::ops::Range;

use nostr_sdk::prelude::*;

/// Who engaged with whom, across every list. The largest set of keys that engagement ties
/// together is the network, and an author's own group is what the author alone ties to it.
pub struct Network {
    positions: HashMap<PublicKey, usize>,
    graph: Graph,
}

impl Network {
    pub fn new(ties: impl IntoIterator<Item = [PublicKey; 2]>) -> Self {
        let mut positions = HashMap::new();
        let ties: Vec<[usize; 2]> = ties
            .into_iter()
            .map(|tie| {
                tie.map(|key| {
                    let next = positions.len();
                    *positions.entry(key).or_insert(next)
                })
            })
            .collect();

        let mut neighbors = vec![BTreeSet::new(); positions.len()];
        for [a, b] in ties {
            neighbors[a].insert(b);
            neighbors[b].insert(a);
        }
        let neighbors: Vec<Vec<usize>> = neighbors
            .into_iter()
            .map(|keys| keys.into_iter().collect())
            .collect();

        Self {
            positions,
            graph: Graph::new(&neighbors),
        }
    }

    /// Whether `engager` still belongs to the network once `author` is taken out of it.
    pub fn outside(&self, author: &PublicKey, engager: &PublicKey) -> bool {
        match (self.positions.get(author), self.positions.get(engager)) {
            (Some(&author), Some(&engager)) => self.graph.outside(author, engager),
            (None, Some(&engager)) => self.graph.in_network(engager),
            _ => false,
        }
    }
}

/// Where the network is once a node is gone.
enum Without {
    /// In the node's own component: a position in its `cut`, or their number for everything else.
    Piece(usize),
    /// In another component.
    Elsewhere(Range<usize>),
}

struct Graph {
    /// When the depth-first walk entered each node. A subtree of the walk is a range of these.
    entered: Vec<usize>,
    /// Connected components, in the order the walk met them.
    components: Vec<Range<usize>>,
    /// The component that is larger than all others.
    main: Option<Range<usize>>,
    /// Per node, the subtrees that it alone ties to the rest.
    cut: Vec<Vec<Range<usize>>>,
    /// Per node, `None` when no piece of the graph without it is larger than all others.
    network: Vec<Option<Without>>,
}

impl Graph {
    fn new(neighbors: &[Vec<usize>]) -> Self {
        const UNSEEN: usize = usize::MAX;
        let count = neighbors.len();
        let mut entered = vec![UNSEEN; count];
        let mut low = vec![0; count];
        let mut size = vec![1; count];
        let mut cut = vec![Vec::new(); count];
        let mut components: Vec<Range<usize>> = Vec::new();
        let mut clock = 0;

        for root in 0..count {
            if entered[root] != UNSEEN {
                continue;
            }
            let start = clock;
            let mut path = vec![(root, 0)];
            while let Some((node, next)) = path.last_mut() {
                let node = *node;
                if *next == 0 {
                    entered[node] = clock;
                    low[node] = clock;
                    clock += 1;
                }
                if let Some(&neighbor) = neighbors[node].get(*next) {
                    *next += 1;
                    if entered[neighbor] == UNSEEN {
                        path.push((neighbor, 0));
                    } else {
                        low[node] = low[node].min(entered[neighbor]);
                    }
                    continue;
                }
                path.pop();
                if let Some(&(parent, _)) = path.last() {
                    size[parent] += size[node];
                    low[parent] = low[parent].min(low[node]);
                    // Nothing below `node` reaches above `parent`: without it, that subtree is cut off.
                    if low[node] >= entered[parent] {
                        cut[parent].push(entered[node]..entered[node] + size[node]);
                    }
                }
            }
            components.push(start..clock);
        }

        let mut largest: Vec<&Range<usize>> = components.iter().collect();
        largest.sort_by_key(|component| std::cmp::Reverse(component.len()));
        largest.truncate(3);
        let len = |component: Option<&&Range<usize>>| component.map_or(0, |c| c.len());
        let main = (len(largest.first()) > len(largest.get(1))).then(|| largest[0].clone());

        let network = (0..count)
            .map(|node| {
                let own = component(&components, entered[node]);
                let mut others = largest.iter().filter(|other| **other != own);
                let (other, next_other) = (others.next(), others.next());

                let cut_off: usize = cut[node].iter().map(Range::len).sum();
                let mut pieces: Vec<(usize, usize)> = cut[node]
                    .iter()
                    .map(Range::len)
                    .chain([own.len() - 1 - cut_off])
                    .enumerate()
                    .map(|(piece, size)| (size, piece))
                    .collect();
                pieces.sort_unstable();
                let (size, piece) = pieces.pop()?;
                let next = pieces.last().map_or(0, |(size, _)| *size);

                if size > next.max(len(other)) {
                    Some(Without::Piece(piece))
                } else if len(other) > size.max(len(next_other)) {
                    other.map(|other| Without::Elsewhere((*other).clone()))
                } else {
                    None
                }
            })
            .collect();

        Self {
            entered,
            main,
            cut,
            network,
            components,
        }
    }

    fn in_network(&self, node: usize) -> bool {
        let at = self.entered[node];
        self.main.as_ref().is_some_and(|main| main.contains(&at))
    }

    fn outside(&self, node: usize, other: usize) -> bool {
        let at = self.entered[other];
        match &self.network[node] {
            None => false,
            Some(Without::Elsewhere(component)) => component.contains(&at),
            Some(Without::Piece(piece)) => {
                let cut = &self.cut[node];
                let below = cut.partition_point(|subtree| subtree.end <= at);
                let found = match cut.get(below) {
                    Some(subtree) if subtree.contains(&at) => below,
                    _ => cut.len(),
                };
                found == *piece && component(&self.components, self.entered[node]).contains(&at)
            }
        }
    }
}

fn component(components: &[Range<usize>], at: usize) -> &Range<usize> {
    &components[components.partition_point(|component| component.end <= at)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(count: usize, ties: &[[usize; 2]]) -> (Vec<Vec<usize>>, Graph) {
        let mut neighbors = vec![BTreeSet::new(); count];
        for &[a, b] in ties {
            neighbors[a].insert(b);
            neighbors[b].insert(a);
        }
        let neighbors: Vec<Vec<usize>> = neighbors
            .into_iter()
            .map(|nodes| nodes.into_iter().collect())
            .collect();
        let graph = Graph::new(&neighbors);
        (neighbors, graph)
    }

    /// The definition, spelled out: remove `node`, and see whether `neighbor` sits in the
    /// one component that is larger than all others.
    fn outside_by_definition(neighbors: &[Vec<usize>], node: usize, neighbor: usize) -> bool {
        let mut component = vec![usize::MAX; neighbors.len()];
        let mut sizes = Vec::new();
        for start in 0..neighbors.len() {
            if start == node || component[start] != usize::MAX {
                continue;
            }
            let mut todo = vec![start];
            component[start] = sizes.len();
            let mut size = 0;
            while let Some(at) = todo.pop() {
                size += 1;
                for &next in &neighbors[at] {
                    if next != node && component[next] == usize::MAX {
                        component[next] = sizes.len();
                        todo.push(next);
                    }
                }
            }
            sizes.push(size);
        }
        let largest = sizes[component[neighbor]];
        sizes.iter().filter(|size| **size >= largest).count() == 1
    }

    #[test]
    fn keeps_out_a_closed_group_and_a_key_that_engaged_with_no_one_else() {
        // 0 to 4 and 9 are the network, 5 engaged with 4 only, and 6 to 8 only know each other.
        let network = [
            [0, 1],
            [1, 2],
            [2, 0],
            [0, 9],
            [9, 1],
            [2, 3],
            [3, 4],
            [4, 5],
        ];
        let closed = [[6, 7], [7, 8], [8, 6]];
        let (_, graph) = graph(10, &[network.as_slice(), &closed].concat());

        assert!(graph.outside(0, 1));
        assert!(graph.outside(4, 3));
        assert!(!graph.outside(4, 5));
        assert!(!graph.outside(6, 7));
        // 3 holds 4 and 5 to the network: for 3 they are its own group, and 2 is not.
        assert!(!graph.outside(3, 4));
        assert!(graph.outside(3, 2));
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
            let ties: Vec<[usize; 2]> = (0..random(2 * count))
                .map(|_| [random(count), random(count)])
                .filter(|[a, b]| a != b)
                .collect();
            let (neighbors, graph) = graph(count, &ties);
            for node in 0..count {
                for other in (0..count).filter(|other| *other != node) {
                    assert_eq!(
                        graph.outside(node, other),
                        outside_by_definition(&neighbors, node, other),
                        "{node} and {other} in {ties:?}"
                    );
                }
            }
        }
    }
}
