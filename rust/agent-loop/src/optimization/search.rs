//! A* over observed tool-batch boundaries. Adjacent edges cost the number of
//! started calls. Equal, certified states can be joined at zero cost within a
//! barrier-free segment. The terminal (first verified goal) always stays on the
//! measured path. Search never executes a tool.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

#[derive(Clone, Copy)]
pub(super) struct Edge {
    pub(super) calls: usize,
    /// A false edge cannot be crossed by a shortcut.
    pub(super) may_skip: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Path {
    pub(super) keep: Vec<bool>,
    pub(super) calls: usize,
}

impl Path {
    fn new(keep: Vec<bool>, calls: usize) -> Self {
        Self { keep, calls }
    }
}

/// `checkpoints[i]` is the boundary before edge `i`. `None` never matches.
/// Ties on calls prefer fewer omitted batches, then stable timeline order.
pub(super) fn shortest_path(checkpoints: &[Option<[u8; 32]>], edges: &[Edge]) -> Path {
    if checkpoints.len() != edges.len() + 1 {
        return keep_all(edges);
    }
    let terminal = edges.len();
    let mut shortcuts = vec![None; checkpoints.len()];
    let mut mandatory = vec![0usize; checkpoints.len()];
    let mut next = HashMap::new();
    for (from, (checkpoint, edge)) in checkpoints.iter().zip(edges).enumerate().rev() {
        // The cost of unavoidable edges is a consistent lower bound. A shortcut
        // can't bypass a barrier, and we never shortcut the final edge.
        mandatory[from] = mandatory[from + 1];
        if !edge.may_skip || from + 1 == terminal {
            mandatory[from] = mandatory[from].saturating_add(edge.calls);
            next.clear();
        }
        if let Some(fingerprint) = checkpoint {
            // Linking the next occurrence suffices: a longer shortcut is the
            // chain of those links, with the same cost and total omitted batches.
            shortcuts[from] = next.insert(*fingerprint, from);
        }
    }

    let mut best = vec![None; checkpoints.len()];
    let mut parent: Vec<Option<(usize, bool)>> = vec![None; checkpoints.len()];
    let mut queue = BinaryHeap::new();
    best[0] = Some((0usize, 0usize));
    queue.push(Reverse((mandatory[0], 0usize, 0usize, 0usize)));
    while let Some(Reverse((_, omitted, calls, node))) = queue.pop() {
        if best[node] != Some((calls, omitted)) {
            continue;
        }
        if node == terminal {
            let mut keep = vec![false; edges.len()];
            let mut node = terminal;
            while let Some((from, skipped)) = parent[node] {
                if !skipped {
                    keep[from] = true;
                }
                node = from;
            }
            return Path::new(keep, calls);
        }
        let adjacent = (node + 1, edges[node].calls, false);
        let shortcut = shortcuts[node].map(|to| (to, 0, true));
        for (to, edge_cost, skipped) in std::iter::once(adjacent).chain(shortcut) {
            let calls = calls.saturating_add(edge_cost);
            let omitted = omitted + if skipped { to - node } else { 0 };
            if best[to].is_some_and(|cost| cost <= (calls, omitted)) {
                continue;
            }
            best[to] = Some((calls, omitted));
            parent[to] = Some((node, skipped));
            queue.push(Reverse((
                calls.saturating_add(mandatory[to]),
                omitted,
                calls,
                to,
            )));
        }
    }
    keep_all(edges)
}

fn keep_all(edges: &[Edge]) -> Path {
    let calls = edges
        .iter()
        .fold(0usize, |total, edge| total.saturating_add(edge.calls));
    Path::new(vec![true; edges.len()], calls)
}

#[cfg(test)]
mod tests {
    use super::{shortest_path, Edge, Path};

    /// Not a certified state: `None` carries no equivalence information at all.
    const UNVERIFIED: Option<[u8; 32]> = None;

    /// A measured step the parent found eligible for skipping.
    fn skippable(calls: usize) -> Edge {
        Edge {
            calls,
            may_skip: true,
        }
    }

    /// A measured step that no skip may cross.
    fn barrier(calls: usize) -> Edge {
        Edge {
            calls,
            may_skip: false,
        }
    }

    /// A host-certified state.
    fn fp(byte: u8) -> Option<[u8; 32]> {
        Some([byte; 32])
    }

    fn plan(keep: &[bool], calls: usize) -> Path {
        Path::new(keep.to_vec(), calls)
    }

    /// Every returned plan must carry one flag per measured edge and report exactly the
    /// calls of the steps it keeps.
    fn assert_consistent(path: &Path, edges: &[Edge]) {
        assert_eq!(path.keep.len(), edges.len());
        let mut total = 0usize;
        for (edge, kept) in edges.iter().zip(path.keep.iter()) {
            if *kept {
                total = total.saturating_add(edge.calls);
            }
        }
        assert_eq!(total, path.calls);
    }

    #[test]
    fn empty_timeline_has_no_steps() {
        // No boundaries at all, and a single boundary that already is the goal.
        assert_eq!(shortest_path(&[], &[]), plan(&[], 0));
        assert_eq!(shortest_path(&[UNVERIFIED], &[]), plan(&[], 0));
    }

    #[test]
    fn single_measured_step_is_kept() {
        let edges = [skippable(5)];
        let path = shortest_path(&[UNVERIFIED, UNVERIFIED], &edges);
        assert_eq!(path, plan(&[true], 5));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn no_repeats_keeps_the_whole_timeline() {
        let edges = [skippable(2), skippable(9)];
        let path = shortest_path(&[fp(1), fp(2), fp(3)], &edges);
        assert_eq!(path, plan(&[true, true], 11));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn repeated_certified_checkpoint_drops_the_redundant_span() {
        // Boundaries 0 and 2 are the same host-certified state, so the 3 + 4 calls between
        // them are redundant work: jump 0 -> 2 and perform only the last step.
        let edges = [skippable(3), skippable(4), skippable(7)];
        let checkpoints = [fp(1), fp(2), fp(1), fp(3)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[false, false, true], 7));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn barrier_on_the_first_crossed_step_blocks_the_skip() {
        let edges = [barrier(3), skippable(4), skippable(7)];
        let checkpoints = [fp(1), fp(2), fp(1), fp(3)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[true, true, true], 14));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn barrier_inside_the_span_blocks_the_skip() {
        // Same shape, but the barrier is the second crossed step instead of the first.
        let edges = [skippable(3), barrier(4), skippable(7)];
        let checkpoints = [fp(1), fp(2), fp(1), fp(3)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[true, true, true], 14));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn barrier_limits_skipping_to_its_own_segment() {
        // The repeat of fingerprint 1 is skippable; the repeat of 2 sits across a barrier,
        // so that span has to be performed.
        let edges = [skippable(1), skippable(2), barrier(3), skippable(4)];
        let checkpoints = [fp(1), fp(2), fp(1), fp(3), fp(2)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[false, false, true, true], 7));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn all_barriers_keep_every_step() {
        let edges = [barrier(1), barrier(2), barrier(3)];
        let checkpoints = [fp(1), fp(2), fp(1), fp(2)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[true, true, true], 6));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn zero_cost_adjacent_steps_are_kept() {
        // Free steps buy nothing by being skipped, so chronology is preserved.
        let edges = [skippable(0), skippable(0), skippable(0)];
        let checkpoints = [UNVERIFIED, UNVERIFIED, UNVERIFIED, UNVERIFIED];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[true, true, true], 0));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn zero_cost_repeat_prefers_keeping_over_skipping() {
        // Skipping 0 -> 1 saves no calls, so the cheaper-on-tie plan keeps both steps.
        let edges = [skippable(0), skippable(0)];
        let checkpoints = [fp(1), fp(1), UNVERIFIED];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[true, true], 0));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn zero_cost_prefix_with_paid_tail_and_paid_skip() {
        // The leading free step stays; the paid duplicate 2 -> 3 is skipped.
        let edges = [skippable(0), skippable(7), skippable(2), skippable(5)];
        let checkpoints = [UNVERIFIED, UNVERIFIED, fp(1), fp(1), fp(2)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[true, true, false, true], 12));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn zero_cost_route_through_a_skip_reaches_the_goal() {
        // The goal is only zero-reachable via a skip edge; A* must still land on 0 calls.
        let edges = [skippable(4), skippable(0)];
        let checkpoints = [fp(1), fp(1), fp(2)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[false, true], 0));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn unknown_coordinates_never_produce_a_skip() {
        // Only the certified 1s at nodes 1 and 3 match; the `None`s in between are not
        // equal to anything, not even to each other.
        let edges = [skippable(2), skippable(5), skippable(5), skippable(3)];
        let checkpoints = [UNVERIFIED, fp(1), UNVERIFIED, fp(1), fp(2)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[true, false, false, true], 5));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn terminal_fingerprint_is_never_a_skip_target() {
        // The parent removes the goal's fingerprint; if one slips through, the goal is
        // still reached by a real arrival instead of a jump.
        let edges = [skippable(4), skippable(6)];
        let checkpoints = [fp(1), UNVERIFIED, fp(1)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[true, true], 10));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn mismatched_lengths_keep_every_step() {
        // Caller bug: degrade to performing every measured step, never to a partial plan.
        let edges = [skippable(3)];
        assert_eq!(shortest_path(&[UNVERIFIED], &edges), plan(&[true], 3));
        let long = [UNVERIFIED, UNVERIFIED, UNVERIFIED];
        assert_eq!(shortest_path(&long, &edges), plan(&[true], 3));
    }

    #[test]
    fn plan_is_deterministic_and_ordered() {
        // Two equally cheap routes exist; the result must be stable across runs and must
        // still be a chronological plan over the measured edges.
        let edges = [skippable(2), skippable(2), skippable(2), skippable(2)];
        let checkpoints = [fp(1), fp(2), fp(1), fp(2), fp(3)];
        let first = shortest_path(&checkpoints, &edges);
        let second = shortest_path(&checkpoints, &edges);
        assert_eq!(first, second);
        assert_eq!(first.calls, 4);
        assert_eq!(first.keep.len(), edges.len());
        assert!(first.keep.iter().any(|kept| *kept));
        assert_consistent(&first, &edges);
    }

    #[test]
    fn zero_cost_steps_make_the_skip_unnecessary() {
        // Two free steps already carry the timeline to the repeat at node 2, so the skip
        // 0 -> 2 saves nothing and loses the fewer-skips tie-break. Every step is kept and
        // the paid tail is paid exactly once.
        let edges = [skippable(0), skippable(0), skippable(6), skippable(1)];
        let checkpoints = [fp(1), fp(2), fp(1), fp(3), fp(1)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[true, true, true, true], 7));
        assert_consistent(&path, &edges);
    }

    #[test]
    fn zero_cost_steps_do_not_hide_a_paid_route() {
        // Free steps on both sides of a paid duplicate: skipping it is still the cheaper
        // route, and the free steps around it stay in the plan.
        let edges = [skippable(0), skippable(9), skippable(4), skippable(1)];
        let checkpoints = [fp(1), fp(2), fp(1), fp(3), fp(1)];
        let path = shortest_path(&checkpoints, &edges);
        assert_eq!(path, plan(&[false, false, true, true], 5));
        assert_consistent(&path, &edges);
    }
}
