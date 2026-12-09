//! Session-local tool optimization from host evidence and bounded model reviews.

mod goal;
mod review;
mod search;

pub use goal::{Checkpoint, GoalReport, GoalState};

use self::goal::{GoalTrace, Sample, MAX_TRACE_CALLS};
use self::review::{ReviewLedger, REVIEW_TOOL};
use crate::model::{Message, Role, ToolCall};
use crate::tool::{ToolRegistry, ToolResult};
use crate::tool_loop::ToolExecution;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const NOTE_NAME: &str = "tool_optimization";
const MEMORY_NAME: &str = "tool_optimization_memory";

#[derive(Default)]
pub(crate) struct Optimizer {
    base: Option<Vec<Value>>,
    frozen: Option<Vec<Value>>,
    review_enabled: bool,
    ledger: ReviewLedger,
    costs: BTreeMap<String, ToolCost>,
    goal: Option<Goal>,
    report: Option<GoalReport>,
    revision: Option<u64>,
    history_gap: bool,
}

struct Goal {
    probe: Box<dyn Fn() -> GoalState + Send + Sync>,
    trace: Option<GoalTrace>,
}

#[derive(Default, Serialize)]
struct ToolCost {
    started_calls: u64,
    omissible_calls: u64,
    model_samples: u64,
    #[serde(skip)]
    model_total: u64,
}

impl ToolCost {
    fn measured_cost(&self) -> Option<u64> {
        // Integer fixed point. 100 is one call; the extra cost reflects observed redundancy.
        (u128::from(self.omissible_calls) * 100)
            .checked_div(u128::from(self.started_calls))
            .map(|penalty| 100 + penalty as u64)
    }

    fn model_cost(&self) -> Option<u64> {
        self.model_total.checked_div(self.model_samples)
    }
}

impl Optimizer {
    pub(crate) fn init_schemas(&mut self, registry: &ToolRegistry) {
        if self.base.is_none() {
            let mut schemas = registry.wire_schemas();
            self.review_enabled = !schemas.is_empty()
                && schemas
                    .iter()
                    .all(|schema| name(schema) != Some(REVIEW_TOOL));
            if self.review_enabled {
                let mut review_schema = review::schema();
                review_schema.parameters =
                    crate::result_selector::schema_with_result_selector(&review_schema.parameters);
                schemas.push(review_schema.wire());
            }
            self.base = Some(schemas);
        }
    }

    pub(crate) fn schemas(&self) -> &[Value] {
        self.frozen
            .as_deref()
            .or(self.base.as_deref())
            .unwrap_or(&[])
    }

    pub(crate) fn track_goal(
        &mut self,
        limit: usize,
        probe: impl Fn() -> GoalState + Send + Sync + 'static,
    ) {
        self.goal = Some(Goal {
            probe: Box::new(probe),
            trace: Some(GoalTrace::new(limit)),
        });
        self.report = None;
    }

    pub(crate) fn report(&self) -> Option<&GoalReport> {
        self.report.as_ref()
    }

    pub(crate) fn before_step(&mut self, observable: bool, gap: bool, messages: &mut Vec<Message>) {
        let Some(observed) = self.observe(observable, messages) else {
            return;
        };
        let Some(trace) = self.goal.as_mut().and_then(|goal| goal.trace.as_mut()) else {
            return;
        };
        let history_gap = std::mem::take(&mut self.history_gap);
        trace.observe(observed);
        if trace.boundary(observed, gap || history_gap) {
            self.finish_goal(false, messages);
        }
    }

    pub(crate) fn after_batch(
        &mut self,
        calls: &[ToolCall],
        outcomes: &[ToolExecution],
        observable: bool,
        messages: &mut Vec<Message>,
    ) {
        let before = self.revision;
        let observed = self.observe(observable, messages);
        // A batch that spans a revision change is measured as a whole; its calls are
        // counted but not attributed to the new environment.
        let stable = before == self.revision;
        for (call, outcome) in calls.iter().zip(outcomes) {
            let known = self.is_world_tool(&call.function.name);
            self.ledger.record(call, outcome.started && stable && known);
            if outcome.started && stable && known {
                let cost = self.costs.entry(call.function.name.clone()).or_default();
                cost.started_calls = cost.started_calls.saturating_add(1);
            }
        }
        if let (Some(observed), Some(trace)) = (
            observed,
            self.goal.as_mut().and_then(|goal| goal.trace.as_mut()),
        ) {
            trace.observe(observed);
            let eligible = observable
                && outcomes.iter().all(|outcome| {
                    outcome.started && !outcome.result.error && outcome.result.task_uid.is_none()
                });
            let count = outcomes.iter().filter(|outcome| outcome.started).count();
            let samples = calls
                .iter()
                .zip(outcomes)
                .filter(|(call, outcome)| {
                    outcome.started && review::valid_id(&call.id) && call.function.name.len() <= 128
                })
                .take(MAX_TRACE_CALLS)
                .map(|(call, _)| Sample {
                    id: call.id.clone(),
                    name: call.function.name.clone(),
                })
                .collect();
            if trace.after_batch(samples, count, observed, eligible) {
                self.finish_goal(count != 0, messages);
            }
        }
    }

    fn observe(&mut self, observable: bool, messages: &mut Vec<Message>) -> Option<GoalState> {
        let goal = self.goal.as_ref()?;
        let observed = if observable {
            (goal.probe)()
        } else {
            GoalState::Unknown
        };
        // An unknown revision carries no change signal; only a known revision that
        // differs from the recorded one invalidates measurements.
        if let Some(revision) = observed
            .revision()
            .filter(|_| observed != GoalState::Reached)
        {
            if self.revision != Some(revision) {
                let previous = self.revision.replace(revision);
                self.report = None;
                if previous.is_some() || !self.costs.is_empty() {
                    self.costs.clear();
                    self.ledger.invalidate();
                    messages.push(note(
                        NOTE_NAME,
                        json!({
                            "environment_revision": revision,
                            "prior_tool_costs": "stale. Use current observations."
                        }),
                    ));
                }
            }
        }
        Some(observed)
    }

    fn finish_goal(&mut self, after_batch: bool, messages: &mut Vec<Message>) {
        let Some(trace) = self.goal.as_mut().and_then(|goal| goal.trace.take()) else {
            return;
        };
        let result = trace.finish(after_batch);
        for (name, revision) in result.omitted {
            if let (Some(revision), Some(current)) = (revision, self.revision) {
                if revision != current {
                    continue;
                }
                if let Some(cost) = self.costs.get_mut(&name) {
                    cost.omissible_calls = cost
                        .omissible_calls
                        .saturating_add(1)
                        .min(cost.started_calls);
                }
            }
        }
        messages.push(note(
            NOTE_NAME,
            json!({"goal_report": compact_report(&result.report)}),
        ));
        self.report = Some(result.report);
    }

    pub(crate) fn is_review(&self, call: &ToolCall) -> bool {
        self.review_enabled && call.function.name == REVIEW_TOOL
    }

    pub(crate) fn reject_mixed_review(&mut self, calls: &[ToolCall]) -> Vec<ToolResult> {
        calls
            .iter()
            .map(|call| {
                self.ledger.record(call, false);
                ToolResult::err(call, "review_tool_cost must be called alone")
            })
            .collect()
    }

    pub(crate) fn record_unstarted(&mut self, call: &ToolCall) {
        self.ledger.record(call, false);
    }

    pub(crate) fn mark_history_gap(&mut self) {
        self.history_gap = true;
    }

    pub(crate) fn review(&mut self, call: &ToolCall) -> ToolResult {
        self.ledger.record(call, false);
        match self.ledger.accept(call) {
            Ok((name, estimate)) => {
                let cost = self.costs.entry(name.clone()).or_default();
                cost.model_samples = cost.model_samples.saturating_add(1);
                cost.model_total = cost.model_total.saturating_add(u64::from(estimate));
                ToolResult::ok(
                    call,
                    json!({
                        "tool": name,
                        "model_estimate": estimate,
                        "model_cost": cost.model_cost(),
                        "measured_call_cost_x100": cost.measured_cost(),
                        "model_samples": cost.model_samples
                    })
                    .to_string(),
                )
            }
            Err(error) => ToolResult::err(call, error),
        }
    }

    pub(crate) fn refresh_after_discard(&mut self) -> Option<Message> {
        self.mark_history_gap();
        let mut updated = self.base.clone()?;
        for schema in &mut updated {
            let Some(cost) = name(schema).and_then(|name| self.costs.get(name)) else {
                continue;
            };
            let description = &mut schema["function"]["description"];
            let mut text = description.as_str().unwrap_or_default().to_owned();
            if let Some(measured) = cost.measured_cost() {
                text.push_str(&format!(
                    "\nMeasured call cost {measured} (baseline 100; higher values reflect observed omissible calls)."
                ));
            }
            if cost.omissible_calls != 0 {
                text.push_str(" Avoid repeating an operation when its required result and evidence are already available.");
            }
            if let Some(estimated) = cost.model_cost() {
                text.push_str(&format!(" Model estimate {estimated}/8."));
            }
            if let Some(revision) = self.revision {
                text.push_str(&format!(
                    " Evidence applies to environment revision {revision}."
                ));
            }
            text.push_str(" Use these estimates only among tools that satisfy the current goal and its checks.");
            *description = Value::String(text);
        }
        self.frozen = Some(updated);
        if self.costs.is_empty() && self.report.is_none() {
            return None;
        }
        Some(note(
            MEMORY_NAME,
            json!({
                "environment_revision": self.revision,
                "goal_report": self.report.as_ref().map(compact_report),
                "tool_costs": self.costs.iter().take(8).map(|(name, cost)| json!({
                    "tool": name,
                    "measured_call_cost_x100": cost.measured_cost(),
                    "model_cost": cost.model_cost(),
                    "evidence": cost
                })).collect::<Vec<_>>()
            }),
        ))
    }

    fn is_world_tool(&self, tool: &str) -> bool {
        tool.len() <= 128
            && (!self.review_enabled || tool != REVIEW_TOOL)
            && self
                .base
                .as_ref()
                .is_some_and(|schemas| schemas.iter().any(|schema| name(schema) == Some(tool)))
    }
}

fn name(schema: &Value) -> Option<&str> {
    schema["function"]["name"].as_str()
}

fn compact_report(report: &GoalReport) -> Value {
    json!({
        "executed_calls": report.executed_calls,
        "shortest_observed_calls": report.shortest_observed_calls,
        "omitted_call_count": report.omitted_call_ids.len(),
        "omitted_call_ids": report.omitted_call_ids.iter().take(8).collect::<Vec<_>>(),
        "reached_after_tool_batch": report.reached_after_tool_batch,
        "external_influence_bps": report.external_influence_bps,
        "comparable_intervals": report.comparable_intervals,
        "externally_changed_intervals": report.externally_changed_intervals
    })
}

fn note(name: &str, value: Value) -> Message {
    let mut message = Message::user(value.to_string());
    message.name = Some(name.to_owned());
    message
}

pub(crate) fn is_memory(message: &Message) -> bool {
    message.role == Role::User && message.name.as_deref() == Some(MEMORY_NAME)
}

pub(crate) fn is_note(message: &Message) -> bool {
    message.role == Role::User && matches!(message.name.as_deref(), Some(NOTE_NAME | MEMORY_NAME))
}

pub(crate) fn is_review_result(message: &Message) -> bool {
    message.role == Role::Tool && message.name.as_deref() == Some(REVIEW_TOOL)
}

#[cfg(test)]
mod tests {
    use super::{is_memory, Optimizer, ToolCost};
    use crate::model::{Message, Role};
    use crate::optimization::{Checkpoint, GoalReport, GoalState};
    use crate::tool::ToolRegistry;
    use crate::tools::EchoTool;
    use serde_json::Value;

    fn description<'a>(schemas: &'a [Value], tool_name: &str) -> &'a str {
        schemas
            .iter()
            .find(|schema| schema["function"]["name"].as_str() == Some(tool_name))
            .and_then(|schema| schema["function"]["description"].as_str())
            .expect("tool schema and description")
    }

    fn checkpoint(revision: u64, byte: u8) -> GoalState {
        GoalState::Pending(Some(Checkpoint {
            environment_revision: revision,
            state: [byte; 32],
        }))
    }

    #[test]
    fn history_gap_waits_until_a_goal_trace_is_available() {
        let mut optimizer = Optimizer::default();
        optimizer.mark_history_gap();
        optimizer.before_step(true, false, &mut Vec::new());
        assert!(optimizer.history_gap);

        optimizer.track_goal(8, || checkpoint(1, 1));
        optimizer.before_step(true, false, &mut Vec::new());
        assert!(!optimizer.history_gap);
    }

    #[test]
    fn measured_cost_handles_empty_and_bounded_counts() {
        assert_eq!(ToolCost::default().measured_cost(), None);
        assert_eq!(
            ToolCost {
                started_calls: 3,
                ..ToolCost::default()
            }
            .measured_cost(),
            Some(100)
        );
        assert_eq!(
            ToolCost {
                started_calls: 3,
                omissible_calls: 3,
                ..ToolCost::default()
            }
            .measured_cost(),
            Some(200)
        );
        assert_eq!(
            ToolCost {
                model_samples: 2,
                model_total: 9,
                ..ToolCost::default()
            }
            .model_cost(),
            Some(4)
        );
    }

    #[test]
    fn tool_schema_stays_clean_until_history_is_discarded() {
        let tools = ToolRegistry::new();
        tools.register(EchoTool);
        let mut optimizer = Optimizer::default();
        optimizer.init_schemas(&tools);

        let initial = optimizer.schemas().to_vec();
        assert!(description(&initial, "echo").contains("Return the provided text"));
        assert!(!description(&initial, "echo").contains("Measured call cost"));

        optimizer.costs.insert(
            "echo".into(),
            ToolCost {
                started_calls: 2,
                omissible_calls: 1,
                model_samples: 2,
                model_total: 10,
            },
        );
        assert_eq!(optimizer.schemas(), initial.as_slice());
        assert!(!description(optimizer.schemas(), "echo").contains("Measured call cost"));

        let memory = optimizer
            .refresh_after_discard()
            .expect("learned cost is persisted after a discard");
        assert!(description(optimizer.schemas(), "echo").contains("Measured call cost 150"));
        assert!(!description(optimizer.schemas(), "echo").contains("150/100"));
        assert!(is_memory(&memory));
        assert_eq!(memory.role, Role::User);
    }

    #[test]
    fn environment_revision_invalidates_old_goal_report_and_costs() {
        let tools = ToolRegistry::new();
        tools.register(EchoTool);
        let mut optimizer = Optimizer::default();
        optimizer.init_schemas(&tools);
        optimizer.track_goal(8, || checkpoint(1, 1));
        optimizer.observe(true, &mut Vec::new());
        optimizer.costs.insert(
            "echo".into(),
            ToolCost {
                started_calls: 1,
                omissible_calls: 0,
                model_samples: 0,
                model_total: 0,
            },
        );
        optimizer.report = Some(GoalReport {
            executed_calls: 1,
            shortest_observed_calls: Some(1),
            omitted_call_ids: Vec::new(),
            reached_after_tool_batch: true,
            comparable_intervals: 0,
            externally_changed_intervals: 0,
            external_influence_bps: None,
        });

        let mut messages: Vec<Message> = Vec::new();
        optimizer.goal.as_mut().unwrap().probe = Box::new(|| checkpoint(2, 2));
        optimizer.observe(true, &mut messages);

        assert!(optimizer.costs.is_empty());
        assert!(optimizer.report().is_none());
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].name.as_deref(), Some("tool_optimization"));
    }
}
