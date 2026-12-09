use crate::model::ToolCall;
use crate::tool::ToolSchema;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;

pub(super) const REVIEW_TOOL: &str = "review_tool_cost";
const MAX_IDS: usize = 2048;
const RECENT_CALLS: usize = 64;
const MAX_COST: u8 = 8;

pub(super) fn schema() -> ToolSchema {
    ToolSchema {
        name: REVIEW_TOOL.into(),
        description: concat!(
            "Optionally estimate the cost of one recently executed tool call on a scale from ",
            "1 (low) to 8 (high). Use its exact call ID. Call alone, at most once per reviewed ",
            "call. The estimate advises future tool selection and cannot certify a goal or waive ",
            "a required check."
        )
        .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "call_id": {"type": "string", "maxLength": 128},
                "estimated_cost": {"type": "integer", "minimum": 1, "maximum": MAX_COST}
            },
            "required": ["call_id", "estimated_cost"],
            "additionalProperties": false
        }),
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    call_id: String,
    estimated_cost: u8,
}

struct SeenCall {
    name: Option<String>,
    seq: usize,
}

#[derive(Default)]
pub(super) struct ReviewLedger {
    seen: HashMap<String, SeenCall>,
    seq: usize,
}

impl ReviewLedger {
    pub(super) fn record(&mut self, call: &ToolCall, reviewable: bool) {
        self.seq = self.seq.saturating_add(1);
        let sequence = self.seq;
        self.seen
            .retain(|_, seen| sequence.saturating_sub(seen.seq) <= RECENT_CALLS);
        if !valid_id(&call.id) {
            return;
        }
        if let Some(previous) = self.seen.get_mut(&call.id) {
            // A repeated ID in the review window cannot identify one unique execution.
            previous.name = None;
            previous.seq = self.seq;
        } else if self.seen.len() < MAX_IDS {
            self.seen.insert(
                call.id.clone(),
                SeenCall {
                    name: reviewable.then(|| call.function.name.clone()),
                    seq: self.seq,
                },
            );
        }
    }

    pub(super) fn invalidate(&mut self) {
        for entry in self.seen.values_mut() {
            entry.name = None;
        }
    }

    pub(super) fn accept(&mut self, call: &ToolCall) -> Result<(String, u8), &'static str> {
        // The parsed form omits the framework's result selector, which is not a review
        // field and should not count against this tool's own argument budget.
        let arguments = call
            .parsed_arguments()
            .map_err(|_| "expected call_id and integer estimated_cost")?;
        if arguments.to_string().len() > 1024 {
            return Err("review arguments exceed the size limit");
        }
        let review: Review = serde_json::from_value(arguments)
            .map_err(|_| "expected call_id and integer estimated_cost")?;
        if !(1..=MAX_COST).contains(&review.estimated_cost) || !valid_id(&review.call_id) {
            return Err("expected a valid call_id and estimated_cost from 1 to 8");
        }
        let Some(target) = self.seen.get_mut(&review.call_id) else {
            return Err("target must be a recent, uniquely identified, executed and unrated call");
        };
        if self.seq.saturating_sub(target.seq) > RECENT_CALLS {
            return Err("target must be a recent, uniquely identified, executed and unrated call");
        }
        target
            .name
            .take()
            .map(|name| (name, review.estimated_cost))
            .ok_or("target must be a recent, uniquely identified, executed and unrated call")
    }
}

#[cfg(test)]
mod tests {
    use super::{ReviewLedger, REVIEW_TOOL};
    use crate::model::{FunctionCall, ToolCall};
    use serde_json::json;

    fn call(id: &str, name: &str, arguments: impl Into<String>) -> ToolCall {
        ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
        }
    }

    fn review(id: &str, target: &str, cost: u8) -> ToolCall {
        call(
            id,
            REVIEW_TOOL,
            json!({"call_id": target, "estimated_cost": cost}).to_string(),
        )
    }

    #[test]
    fn accepts_a_recent_unique_executed_call_once() {
        let mut ledger = ReviewLedger::default();
        ledger.record(&call("target", "echo", "{}"), true);

        assert_eq!(
            ledger.accept(&review("r1", "target", 3)),
            Ok(("echo".into(), 3))
        );
        assert!(ledger.accept(&review("r2", "target", 3)).is_err());

        // Reusing an already-rated ID must not create a fresh reviewable entry.
        ledger.record(&call("target", "echo", "{}"), true);
        assert!(ledger.accept(&review("r3", "target", 3)).is_err());
    }

    #[test]
    fn rejects_unknown_repeated_stale_and_unexecuted_calls() {
        let mut ledger = ReviewLedger::default();
        ledger.record(&call("duplicate", "echo", "{}"), true);
        ledger.record(&call("duplicate", "echo", "{}"), true);
        ledger.record(&call("unstarted", "echo", "{}"), false);
        assert!(ledger.accept(&review("r1", "duplicate", 1)).is_err());
        assert!(ledger.accept(&review("r2", "unstarted", 1)).is_err());
        assert!(ledger.accept(&review("r3", "missing", 1)).is_err());

        ledger.record(&call("old", "echo", "{}"), true);
        for index in 0..64 {
            ledger.record(&call(&format!("recent-{index}"), "echo", "{}"), true);
        }
        assert_eq!(
            ledger.accept(&review("r4", "old", 1)),
            Ok(("echo".into(), 1))
        );
        ledger.record(&call("stale", "echo", "{}"), true);
        for index in 0..65 {
            ledger.record(&call(&format!("new-{index}"), "echo", "{}"), true);
        }
        assert!(ledger.accept(&review("r5", "stale", 1)).is_err());
        assert_eq!(
            ledger.accept(&review("r6", "new-64", 8)),
            Ok(("echo".into(), 8))
        );
    }

    #[test]
    fn recent_window_remains_usable_in_long_sessions_and_revision_invalidates_entries() {
        let mut ledger = ReviewLedger::default();
        for index in 0..2049 {
            ledger.record(&call(&format!("call-{index}"), "echo", "{}"), true);
        }
        assert_eq!(
            ledger.accept(&review("r1", "call-2048", 4)),
            Ok(("echo".into(), 4))
        );

        ledger.record(&call("revision-call", "echo", "{}"), true);
        ledger.invalidate();
        assert!(ledger.accept(&review("r2", "revision-call", 2)).is_err());
    }

    #[test]
    fn enforces_review_cost_and_argument_bounds() {
        let mut ledger = ReviewLedger::default();
        ledger.record(&call("target", "echo", "{}"), true);
        assert!(ledger.accept(&review("r1", "target", 0)).is_err());
        assert!(ledger.accept(&review("r2", "target", 9)).is_err());
        assert!(ledger
            .accept(&call("r3", REVIEW_TOOL, "x".repeat(1025)))
            .is_err());
        assert!(ledger
            .accept(&call(
                "r4",
                REVIEW_TOOL,
                r#"{"call_id":"target","estimated_cost":2,"extra":true}"#
            ))
            .is_err());
    }
}
