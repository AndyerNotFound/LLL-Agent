use crate::agent_loop::AgentLoop;
use crate::context_compactor::ContextCompactor;
use crate::model::{Message, Role};

/// A model request can omit old context without deleting it from the conversation.
pub(super) struct Prompt {
    pub(super) messages: Vec<Message>,
    ordinary_count: usize,
    feedback_start: usize,
    feedback_count: usize,
    system_count: usize,
    budgeted: bool,
    compacted_history: bool,
    omitted_history: bool,
}

impl Prompt {
    pub(super) fn prepare(
        agent: &AgentLoop,
        feedback: &[Message],
        mut budget: usize,
        more_feedback: bool,
    ) -> Self {
        let system_count = usize::from(agent.has_system_prompt);
        let (system, history) = agent.messages.split_at(system_count);
        let mut start = history.len();
        let mut ordinary_count = 0;
        let budgeted = !feedback.is_empty() || agent.deferred_input;
        if !budgeted {
            // Keep the existing provider-overflow behavior for ordinary turns.
            start = 0;
            ordinary_count = agent.pending.len();
        } else {
            // When processing feedback, keep the last tool exchange first if it fits.
            if !feedback.is_empty()
                && history
                    .last()
                    .is_some_and(|message| message.role == Role::Tool)
            {
                take_history(history, &mut start, &mut budget);
            }
            if !more_feedback {
                for message in &agent.pending {
                    if !reserve(&mut budget, ContextCompactor::message_tokens(message)) {
                        break;
                    }
                    ordinary_count += 1;
                }
                if feedback.is_empty() && ordinary_count == 0 && !agent.pending.is_empty() {
                    // Try one oversized ordinary message on its own, letting the provider
                    // decide if it fits. The message stays queued if the provider rejects it.
                    ordinary_count = 1;
                    budget = 0;
                }
            }
            while take_history(history, &mut start, &mut budget) {}
        }

        let mut messages = system.to_vec();
        messages.extend_from_slice(&history[start..]);
        let feedback_start = messages.len();
        messages.extend_from_slice(feedback);
        messages.extend(agent.pending.iter().take(ordinary_count).cloned());
        Self {
            messages,
            ordinary_count,
            feedback_start,
            feedback_count: feedback.len(),
            system_count,
            budgeted,
            compacted_history: false,
            omitted_history: start != 0,
        }
    }

    /// Leave reserved observations intact when the provider has a smaller effective window.
    pub(super) fn shrink(&mut self, agent: &AgentLoop) {
        if !self.budgeted {
            let protected = if agent.optimizer.is_some() {
                self.ordinary_count
            } else {
                0
            };
            if let Some(compacted) =
                ContextCompactor::discard_history(&self.messages, agent.runtime.config(), protected)
            {
                self.messages = compacted;
                self.compacted_history = true;
            }
        } else {
            // Clear lower-priority context. If feedback has already been delivered, try
            // the first deferred ordinary message by itself before leaving it queued.
            self.ordinary_count = if self.feedback_count == 0 {
                self.ordinary_count.min(1)
            } else {
                0
            };
            self.messages
                .truncate(self.feedback_start + self.feedback_count + self.ordinary_count);
            self.omitted_history |= self.system_count < self.feedback_start;
            self.messages.drain(self.system_count..self.feedback_start);
        }
    }

    pub(super) fn keeps_input_on_failure(&self) -> bool {
        self.budgeted
    }

    pub(super) fn world_gap(&self) -> bool {
        // A new user instruction or delivered feedback may change the active task even
        // when it is present in the prompt, so do not join its trajectory to prior work.
        self.omitted_history || self.ordinary_count != 0 || self.feedback_count != 0
    }

    pub(super) fn commit(self, agent: &mut AgentLoop, feedback: Vec<Message>, accepted: bool) {
        if self.compacted_history && (accepted || agent.optimizer.is_none()) {
            // A retry can use a compacted prompt, but only a committed replacement
            // can refresh the optimized schema snapshot.
            agent.apply_compaction(self.messages);
            drop(agent.pending.drain(..self.ordinary_count));
        } else {
            agent.messages.extend(feedback);
            agent
                .messages
                .extend(agent.pending.drain(..self.ordinary_count));
        }
        if !accepted && (self.ordinary_count != 0 || self.feedback_count != 0) {
            if let Some(optimizer) = &mut agent.optimizer {
                optimizer.mark_history_gap();
            }
        }
        agent.deferred_input = self.budgeted && !agent.pending.is_empty();
    }
}

fn reserve(budget: &mut usize, tokens: usize) -> bool {
    if let Some(remaining) = budget.checked_sub(tokens) {
        *budget = remaining;
        true
    } else {
        false
    }
}

fn take_history(history: &[Message], end: &mut usize, budget: &mut usize) -> bool {
    if *end == 0 {
        return false;
    }
    let mut start = *end - 1;
    while start > 0 && history[start].role == Role::Tool {
        start -= 1;
    }
    if !reserve(
        budget,
        ContextCompactor::estimate_tokens(&history[start..*end]),
    ) {
        return false;
    }
    *end = start;
    true
}
