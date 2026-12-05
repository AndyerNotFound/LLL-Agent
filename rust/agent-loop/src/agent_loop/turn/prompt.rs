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
    compacted_history: bool,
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
        if feedback.is_empty() {
            // Keep the existing provider-overflow behavior for ordinary turns.
            start = 0;
            ordinary_count = agent.pending.len();
        } else {
            // Budget the last tool exchange as a unit, before admitting new ordinary inputs.
            if history.last().is_some_and(|message| message.role == Role::Tool) {
                take_history(history, &mut start, &mut budget);
            }
            if !more_feedback {
                for message in &agent.pending {
                    if !reserve(&mut budget, ContextCompactor::message_tokens(message)) {
                        break;
                    }
                    ordinary_count += 1;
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
            compacted_history: false,
        }
    }

    /// Leave reserved observations intact when the provider has a smaller effective window.
    pub(super) fn shrink(&mut self, agent: &AgentLoop) {
        if self.feedback_count == 0 {
            self.messages = ContextCompactor::compact(&self.messages, agent.runtime.config());
            self.compacted_history = true;
        } else {
            self.messages.truncate(self.feedback_start + self.feedback_count);
            self.messages.drain(self.system_count..self.feedback_start);
            self.ordinary_count = 0;
        }
    }

    pub(super) fn commit(self, agent: &mut AgentLoop, feedback: Vec<Message>) {
        if self.compacted_history {
            // Retain the compaction after an ordinary overflow retry, as the loop did
            // before feedback reservations. Never apply it to a preempted attempt.
            agent.messages = self.messages;
            drop(agent.pending.drain(..self.ordinary_count));
        } else {
            agent.messages.extend(feedback);
            agent.messages.extend(agent.pending.drain(..self.ordinary_count));
        }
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
    if !reserve(budget, ContextCompactor::estimate_tokens(&history[start..*end])) {
        return false;
    }
    *end = start;
    true
}
