use super::search::{shortest_path, Edge};
use serde::Serialize;
use std::collections::HashSet;

const MAX_CHECKPOINTS: usize = 4096;
pub(super) const MAX_TRACE_CALLS: usize = 1024;

/// The host's version of the environment and a fingerprint of task-relevant state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// Advance when an external change affects the task, its rules or its capabilities.
    /// Revision identifiers must not be reused during a goal.
    pub environment_revision: u64,
    /// Include relevant side effects, outstanding checks, and evidence needed by later calls.
    pub state: [u8; 32],
}

/// Evidence supplied by the host at a tool-batch boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalState {
    Unknown,
    /// Omit the fingerprint whenever equivalence with another observation is uncertain.
    Pending(Option<Checkpoint>),
    /// The host verified the result and all required checks.
    Reached,
    /// The host also knows the environment revision at the verified goal.
    ReachedAt(Checkpoint),
}

impl GoalState {
    fn checkpoint(self) -> Option<Checkpoint> {
        match self {
            Self::Pending(checkpoint) => checkpoint,
            Self::ReachedAt(checkpoint) => Some(checkpoint),
            Self::Unknown | Self::Reached => None,
        }
    }

    pub(super) fn revision(self) -> Option<u64> {
        self.checkpoint()
            .map(|checkpoint| checkpoint.environment_revision)
    }

    fn reached(self) -> bool {
        matches!(self, Self::Reached | Self::ReachedAt(_))
    }
}

/// The first observed achievement of one host goal, measured in started tool calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GoalReport {
    pub executed_calls: usize,
    /// Minimum within the certified trace. `None` when the search budget was exceeded
    /// or call IDs could not be attributed unambiguously.
    pub shortest_observed_calls: Option<usize>,
    /// A parallel batch is kept or omitted as a whole.
    pub omitted_call_ids: Vec<String>,
    pub reached_after_tool_batch: bool,
    pub comparable_intervals: u64,
    pub externally_changed_intervals: u64,
    /// `floor(10000 * changed / comparable)`. `None` when no interval was comparable.
    pub external_influence_bps: Option<u16>,
}

pub(super) struct Sample {
    pub(super) id: String,
    pub(super) name: String,
}

struct Batch {
    edge: Edge,
    samples: Vec<Sample>,
    revision: Option<u64>,
}

pub(super) struct GoalTrace {
    max_checkpoints: usize,
    checkpoints: Vec<Option<Checkpoint>>,
    batches: Vec<Batch>,
    executed_calls: usize,
    truncated: bool,
    previous_revision: Option<u64>,
    comparable_intervals: u64,
    changed_intervals: u64,
}

pub(super) struct TraceResult {
    pub(super) report: GoalReport,
    pub(super) omitted: Vec<(String, Option<u64>)>,
}

impl GoalTrace {
    pub(super) fn new(max_checkpoints: usize) -> Self {
        Self {
            max_checkpoints: max_checkpoints.min(MAX_CHECKPOINTS),
            checkpoints: Vec::new(),
            batches: Vec::new(),
            executed_calls: 0,
            truncated: max_checkpoints == 0,
            previous_revision: None,
            comparable_intervals: 0,
            changed_intervals: 0,
        }
    }

    pub(super) fn observe(&mut self, state: GoalState) {
        let revision = state.revision();
        if let Some((before, after)) = self.previous_revision.zip(revision) {
            self.comparable_intervals = self.comparable_intervals.saturating_add(1);
            if before != after {
                self.changed_intervals = self.changed_intervals.saturating_add(1);
            }
        }
        self.previous_revision = revision;
    }

    pub(super) fn boundary(&mut self, observed: GoalState, gap: bool) -> bool {
        if self.truncated {
            return observed.reached();
        }
        let checkpoint = observed.checkpoint().filter(|_| !observed.reached());
        match self.checkpoints.last() {
            None => self.checkpoints.push(checkpoint),
            Some(last) if gap || *last != checkpoint || observed.reached() => {
                // A host-side transition always remains in the trace.
                self.record(Vec::new(), 0, checkpoint, false, None);
            }
            Some(_) => {}
        }
        observed.reached()
    }

    pub(super) fn after_batch(
        &mut self,
        samples: Vec<Sample>,
        calls: usize,
        observed: GoalState,
        eligible: bool,
    ) -> bool {
        let before = self.checkpoints.last().copied().flatten();
        let after = observed.checkpoint();
        let revision = before.zip(after).and_then(|(left, right)| {
            (left.environment_revision == right.environment_revision)
                .then_some(left.environment_revision)
        });
        let checkpoint = after.filter(|_| !observed.reached());
        self.record(
            samples,
            calls,
            checkpoint,
            eligible && revision.is_some() && checkpoint.is_some(),
            revision,
        );
        observed.reached()
    }

    fn record(
        &mut self,
        samples: Vec<Sample>,
        calls: usize,
        checkpoint: Option<Checkpoint>,
        may_skip: bool,
        revision: Option<u64>,
    ) {
        self.executed_calls = self.executed_calls.saturating_add(calls);
        if self.truncated {
            return;
        }
        if self.checkpoints.len() >= self.max_checkpoints
            || self.executed_calls > MAX_TRACE_CALLS
            || samples.len() != calls
        {
            self.truncated = true;
            self.checkpoints.clear();
            self.batches.clear();
            return;
        }
        self.batches.push(Batch {
            edge: Edge { calls, may_skip },
            samples,
            revision,
        });
        self.checkpoints.push(checkpoint);
    }

    pub(super) fn finish(self, reached_after_tool_batch: bool) -> TraceResult {
        let mut report = GoalReport {
            executed_calls: self.executed_calls,
            shortest_observed_calls: None,
            omitted_call_ids: Vec::new(),
            reached_after_tool_batch,
            comparable_intervals: self.comparable_intervals,
            externally_changed_intervals: self.changed_intervals,
            external_influence_bps: (u128::from(self.changed_intervals) * 10_000)
                .checked_div(u128::from(self.comparable_intervals))
                .map(|ratio| ratio as u16),
        };
        if self.truncated {
            return TraceResult {
                report,
                omitted: Vec::new(),
            };
        }
        let unique_ids = {
            let mut ids = HashSet::new();
            self.batches
                .iter()
                .flat_map(|batch| &batch.samples)
                .all(|sample| ids.insert(sample.id.as_str()))
        };
        if !unique_ids {
            return TraceResult {
                report,
                omitted: Vec::new(),
            };
        }
        let edges: Vec<_> = self.batches.iter().map(|batch| batch.edge).collect();
        // Revision changes create barriers, so state bytes only compare within one revision.
        let fingerprints: Vec<_> = self
            .checkpoints
            .into_iter()
            .map(|checkpoint| checkpoint.map(|value| value.state))
            .collect();
        let path = shortest_path(&fingerprints, &edges);
        report.shortest_observed_calls = Some(path.calls);
        let mut omitted = Vec::new();
        for (batch, keep) in self.batches.into_iter().zip(path.keep) {
            if !keep {
                for sample in batch.samples {
                    report.omitted_call_ids.push(sample.id);
                    omitted.push((sample.name, batch.revision));
                }
            }
        }
        TraceResult { report, omitted }
    }
}

#[cfg(test)]
mod tests {
    use super::{Checkpoint, GoalState, GoalTrace, Sample};

    fn pending(revision: u64, byte: u8) -> GoalState {
        GoalState::Pending(Some(Checkpoint {
            environment_revision: revision,
            state: [byte; 32],
        }))
    }

    fn sample(id: &str) -> Sample {
        Sample {
            id: id.into(),
            name: "echo".into(),
        }
    }

    #[test]
    fn a_star_report_counts_executed_and_omitted_calls_to_verified_goal() {
        let mut trace = GoalTrace::new(16);
        trace.boundary(pending(1, 1), false);
        assert!(!trace.after_batch(vec![sample("first")], 1, pending(1, 2), true));
        assert!(!trace.after_batch(vec![sample("redundant")], 1, pending(1, 1), true));
        assert!(trace.after_batch(vec![sample("finish")], 1, GoalState::Reached, true));

        let result = trace.finish(true);
        assert_eq!(result.report.executed_calls, 3);
        assert_eq!(result.report.shortest_observed_calls, Some(1));
        assert_eq!(
            result.report.omitted_call_ids,
            vec!["first".to_owned(), "redundant".to_owned()]
        );
        assert!(result.report.reached_after_tool_batch);
        assert_eq!(result.omitted.len(), 2);
        assert!(result
            .omitted
            .iter()
            .all(|(_, revision)| *revision == Some(1)));
    }

    #[test]
    fn an_external_revision_change_is_a_non_skippable_boundary() {
        let mut trace = GoalTrace::new(16);
        trace.observe(pending(1, 1));
        trace.boundary(pending(1, 1), false);
        trace.observe(pending(1, 2));
        assert!(!trace.after_batch(vec![sample("before")], 1, pending(1, 2), true));
        trace.observe(pending(2, 1));
        assert!(!trace.after_batch(vec![sample("revision-change")], 1, pending(2, 1), true));
        trace.observe(GoalState::Reached);
        assert!(trace.after_batch(vec![sample("finish")], 1, GoalState::Reached, true));

        let result = trace.finish(true);
        assert_eq!(result.report.shortest_observed_calls, Some(3));
        assert!(result.report.omitted_call_ids.is_empty());
        assert_eq!(result.report.comparable_intervals, 2);
        assert_eq!(result.report.externally_changed_intervals, 1);
        assert_eq!(result.report.external_influence_bps, Some(5_000));
    }

    #[test]
    fn unknown_checkpoints_and_trace_limits_degrade_to_no_optimization() {
        let mut unknown = GoalTrace::new(8);
        unknown.boundary(GoalState::Pending(None), false);
        assert!(unknown.after_batch(vec![sample("unknown")], 1, GoalState::Reached, true));
        let unknown_result = unknown.finish(true);
        assert_eq!(unknown_result.report.shortest_observed_calls, Some(1));
        assert!(unknown_result.report.omitted_call_ids.is_empty());

        let mut limited = GoalTrace::new(1);
        limited.boundary(pending(1, 1), false);
        assert!(!limited.after_batch(vec![sample("one")], 1, pending(1, 2), true));
        assert!(limited.after_batch(vec![sample("two")], 1, GoalState::Reached, true));
        let limited_result = limited.finish(true);
        assert_eq!(limited_result.report.executed_calls, 2);
        assert_eq!(limited_result.report.shortest_observed_calls, None);
        assert!(limited_result.report.omitted_call_ids.is_empty());
    }

    #[test]
    fn duplicate_call_ids_disable_omission_attribution() {
        let mut trace = GoalTrace::new(8);
        trace.boundary(pending(1, 1), false);
        assert!(!trace.after_batch(vec![sample("same")], 1, pending(1, 2), true));
        assert!(!trace.after_batch(vec![sample("same")], 1, pending(1, 1), true));
        assert!(trace.after_batch(vec![sample("last")], 1, GoalState::Reached, true));

        let result = trace.finish(true);
        assert_eq!(result.report.executed_calls, 3);
        assert_eq!(result.report.shortest_observed_calls, None);
        assert!(result.report.omitted_call_ids.is_empty());
    }
}
