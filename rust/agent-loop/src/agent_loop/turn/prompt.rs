use crate::agent_loop::AgentLoop;
use crate::context_compactor::ContextCompactor;
use crate::model::{Message, Role};

/// A model request can omit old context without deleting it from the conversation.
pub(super) struct Prompt {
    pub(super) messages: Vec<Message>,
    ordinary_count: usize,
    feedback_start: usize,
    feedback_count: usize,
    task_note_count: usize,
    system_count: usize,
    budgeted: bool,
    compacted_history: bool,
    omitted_history: bool,
    /// Absolute index in the agent transcript where the retained history begins.
    /// It changes when the window slides, which invalidates a warm prefix cache.
    window_start: usize,
    /// Leading messages that form the stable cache prefix: the system prompt plus
    /// any installed compaction summary. Appends never touch this region.
    stable_head: usize,
}

impl Prompt {
    pub(super) fn prepare(
        agent: &AgentLoop,
        feedback: &[Message],
        mut budget: usize,
        more_feedback: bool,
    ) -> Self {
        // A system prompt flag without a message would make `split_at` panic, so the
        // count is clamped to what the transcript actually holds.
        let system_count = usize::from(agent.has_system_prompt).min(agent.messages.len());
        let (system, _) = agent.messages.split_at(system_count);
        // The installed prefix stands in for everything the transcript still holds
        // before `tail_start`; only the retained tail is walkable by the budget.
        let retained_start = agent.retained_start();
        let prefix_len = agent.prefix_messages().len();
        let history = &agent.messages[retained_start..];
        let mut start = history.len();
        let mut ordinary_count = 0;
        let mut task_note_count = 0;
        let budgeted = !feedback.is_empty() || agent.deferred_input;
        if !budgeted {
            // Keep the existing provider-overflow behavior for ordinary turns.
            start = 0;
            ordinary_count = agent.pending.len();
            task_note_count = agent.task_notes.len();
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
                // Task-list notes are the lowest-priority context: they are reserved after
                // the tool exchange and ordinary user traffic, and are the first thing the
                // prompt drops when those do not fit.
                for note in &agent.task_notes {
                    let message = Message::system(note.content.as_str());
                    if !reserve(&mut budget, ContextCompactor::message_tokens(&message)) {
                        break;
                    }
                    task_note_count += 1;
                }
            }
            while take_history(history, &mut start, &mut budget) {}
        }

        let mut messages = system.to_vec();
        let stable_head = system_count.saturating_add(prefix_len);
        messages.extend(agent.prefix_messages().iter().cloned());
        messages.extend_from_slice(&history[start..]);
        let feedback_start = messages.len();
        messages.extend_from_slice(feedback);
        messages.extend(agent.pending.iter().take(ordinary_count).cloned());
        messages.extend(
            agent
                .task_notes
                .iter()
                .take(task_note_count)
                .map(|note| Message::system(note.content.as_str())),
        );
        Self {
            messages,
            ordinary_count,
            feedback_start,
            feedback_count: feedback.len(),
            task_note_count,
            system_count,
            budgeted,
            compacted_history: false,
            // Compaction is a durable replacement, not a per-step omission: it is
            // reported to the optimizer once, when it is installed, so a run does not
            // look like it received a new instruction on every later step.
            omitted_history: start != 0,
            window_start: retained_start.saturating_add(start),
            stable_head,
        }
    }

    /// Leading messages whose token sequence is stable for this epoch: the system
    /// prompt plus any installed compaction summary. A cache epoch hashes exactly
    /// this region, so an append to the tail does not move it.
    pub(super) fn cache_head(&self) -> &[Message] {
        &self.messages[..self.stable_head.min(self.messages.len())]
    }

    /// Absolute transcript index of the first retained history message.
    pub(super) fn window_start(&self) -> usize {
        self.window_start
    }

    /// Leave reserved observations intact when the provider has a smaller effective window.
    pub(super) fn shrink(&mut self, agent: &AgentLoop) {
        if agent.compaction.is_some() {
            // The prefix already stands in for the oldest history, so the only room left
            // is the retained tail. Dropping the tail keeps the summary, which is what
            // makes this retry cheaper than the request the provider just rejected.
            let keep = self.system_count + agent.prefix_messages().len();
            self.ordinary_count = 0;
            self.task_note_count = 0;
            self.omitted_history |= keep < self.feedback_start;
            // Drop the queued ordinary messages too: `commit` re-reads them from
            // `pending`, so leaving them here would duplicate them in the transcript.
            self.messages
                .truncate(self.feedback_start + self.feedback_count);
            self.messages.drain(keep..self.feedback_start);
            self.feedback_start = keep;
            self.stable_head = keep;
            self.window_start = keep;
            self.budgeted = true;
            return;
        }
        if !self.budgeted {
            if self.task_note_count != 0 {
                let keep = self.messages.len().saturating_sub(self.task_note_count);
                self.messages.truncate(keep);
                self.task_note_count = 0;
            }
            let protected = if agent.optimizer.is_some() {
                self.ordinary_count
            } else {
                0
            };
            if let Some(compacted) =
                ContextCompactor::discard_history(&self.messages, agent.config(), protected)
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
            self.task_note_count = 0;
            self.messages
                .truncate(self.feedback_start + self.feedback_count + self.ordinary_count);
            self.omitted_history |= self.system_count < self.feedback_start;
            self.messages.drain(self.system_count..self.feedback_start);
        }
        // No compaction is installed on this path, so the retained history begins
        // immediately after the leading system messages.
        self.stable_head = self.system_count;
        self.window_start = self.system_count;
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
            // can refresh the optimized schema snapshot. Task notes are prompt-only
            // context and must never leak into the transcript.
            let mut messages = self.messages;
            if self.task_note_count != 0 {
                let keep = messages.len().saturating_sub(self.task_note_count);
                messages.truncate(keep);
            }
            agent.apply_compaction(messages);
            drop(agent.pending.drain(..self.ordinary_count));
        } else {
            agent.messages.extend(feedback);
            agent
                .messages
                .extend(agent.pending.drain(..self.ordinary_count));
        }
        if accepted {
            for _ in 0..self.task_note_count.min(agent.task_notes.len()) {
                agent.task_notes.pop_front();
            }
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
