use super::AgentLoop;
use crate::harness::Harness;
use crate::model::ToolCall;
use crate::task_list::{ToolObservation, TASK_LIST_TOOL};
use crate::tool::{ToolContext, ToolResult};
use crate::tool_detail::{self, ToolDetail};
use crate::tool_loop::ToolLoop;

impl AgentLoop {
    fn publish_tool_takes(&self, calls: &[ToolCall], results: &[ToolResult], detail: ToolDetail) {
        if !self.foreground {
            return;
        }
        for (call, result) in calls.iter().zip(results) {
            self.runtime.inbox().publish_tool_result(
                &self.session_id,
                &self.agent_id,
                crate::inbox::ToolTake {
                    turn: self.turn_id,
                    tool: result.name.clone(),
                    call_id: result.call_id.clone(),
                    text: tool_detail::take_text(&result.render(), result.error, detail),
                    arguments: Some(tool_detail::take_arguments(call, detail)),
                },
            );
        }
    }

    pub(super) fn world_is_observable(&self) -> bool {
        !self.is_aborted()
            && self.runtime.active_background_count() == 0
            && !self
                .runtime
                .inbox()
                .has_running_tools(&self.session_id, &self.agent_id)
    }

    pub(super) fn run_tool_batch(
        &mut self,
        context: &ToolContext,
        calls: &[ToolCall],
        detail: ToolDetail,
    ) {
        let review_requested = self
            .optimizer
            .as_ref()
            .is_some_and(|optimizer| calls.iter().any(|call| optimizer.is_review(call)));
        if review_requested {
            if let Some(optimizer) = &mut self.optimizer {
                if let [call] = calls {
                    let admission = context.inbox.admit_tool(
                        &context.session_id,
                        &context.agent_id,
                        &context.cancellation,
                    );
                    let result = match admission {
                        Ok(_guard) => optimizer.review(call),
                        Err(reason) => {
                            optimizer.record_unstarted(call);
                            ToolLoop::skipped(call, reason)
                        }
                    };
                    self.publish_tool_takes(calls, std::slice::from_ref(&result), detail);
                    self.messages.extend(Harness::tool_messages(&[result]));
                } else {
                    let results = optimizer.reject_mixed_review(calls);
                    self.publish_tool_takes(calls, &results, detail);
                    self.messages.extend(Harness::tool_messages(&results));
                }
            }
            return;
        }

        let outcomes = Harness::dispatch_tools_tracked(context, calls);
        let results: Vec<_> = outcomes
            .iter()
            .map(|outcome| outcome.result.clone())
            .collect();
        // Automatic task criteria observe real tool executions only. Skipped calls and
        // the task-list tool itself must never satisfy a criterion.
        let observations: Vec<ToolObservation> = outcomes
            .iter()
            .filter(|outcome| outcome.started && outcome.result.name != TASK_LIST_TOOL)
            .map(|outcome| ToolObservation {
                tool: outcome.result.name.clone(),
                ok: !outcome.result.error,
                content: outcome.result.content.clone(),
            })
            .collect();
        if !observations.is_empty() {
            if let Ok(Some(batch)) = self
                .runtime
                .task_lists()
                .observe_tool_results(&self.task_slot, &observations)
            {
                self.publish_auto_completion(&batch);
            }
        }
        self.publish_tool_takes(calls, &results, detail);
        self.messages.extend(Harness::tool_messages(&results));
        if self.optimizer.is_some() {
            let observable = self.world_is_observable();
            if let Some(optimizer) = &mut self.optimizer {
                optimizer.after_batch(calls, &outcomes, observable, &mut self.messages);
            }
        }
    }
}
