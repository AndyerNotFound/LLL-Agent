mod compaction;
mod prompt;
mod tools;

pub(crate) use self::compaction::PendingCompaction;

use super::{AgentLoop, RunResult, RunStatus, TaskNote};
use crate::compaction::CompactionReport;
use crate::context_compactor::ContextCompactor;
use crate::feedback::FeedbackSignal;
use crate::harness::Harness;
use crate::inbox::{AttemptBlocked, AttemptVerdict};
use crate::model::{
    CacheHint, Message, ModelContext, ModelFailure, ModelFailureKind, Reply, Role, Usage,
};
use crate::optimization;
use crate::task_list::{TaskListNoteKind, TaskListNotice};
use crate::tool::{CancellationToken, ToolContext};
use crate::tool_detail::ToolDetail;
use prompt::Prompt;
use serde_json::Value;
use std::io;
use std::thread;
use std::time::{Duration, Instant};

/// Foreground stream events. Text stays provisional until the model attempt is accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStreamEvent<'a> {
    Delta {
        turn_id: u64,
        text: &'a str,
    },
    /// Withdraw the draft for this ID after feedback preempts the attempt.
    Interrupted {
        turn_id: u64,
    },
}

type EventSink<'a> = dyn for<'text> FnMut(RunStreamEvent<'text>) -> io::Result<()> + 'a;

#[derive(Default)]
struct Progress {
    steps: usize,
    retries: usize,
    interrupts: usize,
    usage: Usage,
    last_text: String,
    compactions: Vec<CompactionReport>,
}

#[derive(Default)]
struct Draft {
    visible: bool,
    sink_failed: bool,
}

impl AgentLoop {
    /// Run model steps for this agent. Pass `None` to resume queued work without adding
    /// a user message. Feedback preemption can restart a model attempt inside this call.
    pub fn run(&mut self, user_input: Option<&str>) -> RunResult {
        self.run_inner(user_input, None)
    }

    /// Stream foreground model text. Preemption is reported as a text marker. Hosts that
    /// track or remove drafts can use [`AgentLoop::run_with_events`] instead.
    pub fn run_with_deltas(
        &mut self,
        user_input: Option<&str>,
        on_delta: &mut dyn FnMut(&str) -> io::Result<()>,
    ) -> RunResult {
        self.run_with_events(user_input, &mut |event| match event {
            RunStreamEvent::Delta { text, .. } => on_delta(text),
            RunStreamEvent::Interrupted { .. } => on_delta("\n[model draft interrupted]\n"),
        })
    }

    /// Stream foreground text with turn IDs and an explicit draft interruption event.
    pub fn run_with_events(
        &mut self,
        user_input: Option<&str>,
        on_event: &mut EventSink<'_>,
    ) -> RunResult {
        let on_event = self.foreground.then_some(on_event);
        self.run_inner(user_input, on_event)
    }

    fn run_inner(
        &mut self,
        user_input: Option<&str>,
        mut sink: Option<&mut EventSink<'_>>,
    ) -> RunResult {
        let mut progress = Progress::default();
        let Some(mut run) = self
            .runtime
            .inbox()
            .start_feedback_run(&self.session_id, &self.agent_id)
        else {
            return self.result(
                RunStatus::Error,
                Some("agent address is already running".into()),
                progress,
            );
        };
        if let Some(text) = user_input.filter(|text| !text.is_empty()) {
            self.pending.push_back(Message::user(text));
        }
        let runtime = self.runtime.clone();
        let effective_config = self.config.clone();
        let config = &effective_config;
        if let Some(optimizer) = &mut self.optimizer {
            optimizer.init_schemas(&runtime.agent_tools(&self.session_id, &self.agent_id));
        }
        while progress.steps < config.max_steps {
            if self.is_aborted() {
                return self.aborted(progress);
            }
            self.collect_task_traffic();
            self.collect_task_notes();
            self.refresh_task_reminder();
            self.collect_task_notes();
            if let Err(error) = self.observe_context() {
                return self.result(RunStatus::Error, Some(error.to_string()), progress);
            }
            // The outgoing view carries the installed prefix in place of the messages
            // it replaced, so that cost is reserved here as well.
            let budget = config
                .context_token_limit
                .saturating_sub(self.system_prompt_tokens())
                .saturating_sub(self.prefix_tokens());
            let attempt = match run.begin(&self.cancellation, budget) {
                Ok(attempt) => attempt,
                Err(AttemptBlocked::Aborted) => return self.aborted(progress),
                Err(AttemptBlocked::Oversized(id)) => {
                    let error = format!("feedback {id} exceeds the available context budget");
                    return self.result(RunStatus::Error, Some(error), progress);
                }
                Err(AttemptBlocked::ToolStillRunning) => {
                    let error = "feedback is queued while a timed-out tool is still running; resume after the tool exits";
                    return self.result(RunStatus::Error, Some(error.into()), progress);
                }
            };
            let feedback = attempt.messages();
            let more_feedback = attempt.more;
            let mut prompt =
                Prompt::prepare(self, &feedback, attempt.remaining_budget, more_feedback);
            self.turn_id = self.turn_id.saturating_add(1);
            let mut draft = Draft::default();
            let reply = self.call_model(
                &mut prompt,
                &attempt.token,
                &mut sink,
                &mut draft,
                &mut progress.retries,
            );
            let verdict = attempt.finish(reply.is_ok() && !draft.sink_failed, &self.cancellation);
            if matches!(verdict, AttemptVerdict::Aborted) {
                return self.aborted(progress);
            }
            if matches!(verdict, AttemptVerdict::Interrupted) && !draft.sink_failed {
                if draft.visible {
                    if let Some(on_event) = sink.as_deref_mut() {
                        if on_event(RunStreamEvent::Interrupted {
                            turn_id: self.turn_id,
                        })
                        .is_err()
                        {
                            return self.result(
                                RunStatus::Error,
                                Some(ModelFailure::delta_sink().detail),
                                progress,
                            );
                        }
                    }
                }
                if self.is_aborted() {
                    return self.aborted(progress);
                }
                if progress.interrupts >= config.max_feedback_interrupts {
                    return self.result(
                        RunStatus::MaxSteps,
                        Some("feedback interruption limit reached".into()),
                        progress,
                    );
                }
                progress.interrupts += 1;
                continue;
            }
            progress.steps += 1;
            let reply = if draft.sink_failed {
                Err(ModelFailure::delta_sink())
            } else {
                reply
            };
            let (reply, model_name, tool_detail) = match reply {
                Ok(pair) => pair,
                Err(error) => {
                    // Keep the ordinary transcript on failures as in an unprioritized turn.
                    if matches!(verdict, AttemptVerdict::Settled)
                        && !prompt.keeps_input_on_failure()
                    {
                        prompt.commit(self, feedback, false);
                    }
                    return self.result(RunStatus::Error, Some(error.detail), progress);
                }
            };
            let world_gap = prompt.world_gap();
            prompt.commit(self, feedback, true);
            if self.optimizer.is_some() {
                let observable = self.world_is_observable();
                if let Some(optimizer) = &mut self.optimizer {
                    optimizer.before_step(observable, world_gap, &mut self.messages);
                }
            }
            let routed = Harness::receive(reply);
            progress.usage = progress.usage.plus(routed.usage);
            progress.last_text = routed.text;
            if self.foreground && !progress.last_text.is_empty() {
                runtime.inbox().publish_speech(
                    &self.session_id,
                    &self.agent_id,
                    self.turn_id,
                    &progress.last_text,
                    routed.usage,
                );
            }
            let calls = routed.tool_calls;
            self.messages.push(routed.assistant_message);
            if !calls.is_empty() {
                // Compaction is decided here, where the provider's own accounting for
                // this reply is available, and performed after the batch below. A reply
                // without tool calls ends the run, so there is nothing to continue.
                if let Some(policy) = config
                    .compaction
                    .policy_for(Some(config.model.as_str()), model_name.as_deref())
                {
                    if routed.usage.prompt_tokens > policy.threshold_tokens {
                        let _ = self.queue_compaction(policy, routed.usage.prompt_tokens);
                    }
                }
                let context = ToolContext {
                    session_id: self.session_id.clone(),
                    agent_id: self.agent_id.clone(),
                    depth: self.depth,
                    foreground: self.foreground,
                    config: config.clone(),
                    tasks: runtime.tasks().clone(),
                    inbox: runtime.inbox().clone(),
                    runtime: runtime.clone(),
                    cancellation: self.cancellation.child(),
                };
                self.run_tool_batch(&context, &calls, tool_detail);
            }
            if runtime.is_managed_subagent(&self.session_id, &self.agent_id) {
                runtime.subagent_supervisor().checkpoint(
                    &self.session_id,
                    &self.agent_id,
                    self.checkpoint(),
                );
            }
            if let Err(error) = self.observe_context() {
                return self.result(RunStatus::Error, Some(error.to_string()), progress);
            }
            if self.is_aborted() {
                return self.aborted(progress);
            }
            if calls.is_empty() {
                if !more_feedback && self.pending.is_empty() && run.close_if_quiet() {
                    return self.result(RunStatus::Completed, None, progress);
                }
            } else if !config.compaction.is_enabled()
                && self.observed_tokens > config.context_token_limit
                && !(runtime.active_background_count() > 0 && self.foreground)
            {
                // Legacy estimate-based compaction. It stays in force only for a host
                // that configured no per-model threshold, so an existing embedding keeps
                // its behavior and the new path owns every document that opts in.
                if let Some(compacted) =
                    ContextCompactor::discard_history(&self.messages, config, 0)
                {
                    self.apply_compaction(compacted);
                    if let Err(error) = self.observe_context() {
                        return self.result(RunStatus::Error, Some(error.to_string()), progress);
                    }
                }
            } else {
                // The batch has finished, so the foreground work the compaction was
                // queued behind no longer exists. Interrupt the run here, summarize,
                // then continue from the next step.
                //
                // No compaction queued, or a summary that failed: either way the
                // transcript is intact, so the run continues on the full history.
                if let Ok(Some(report)) = self.run_pending_compaction(config) {
                    progress.compactions.push(report);
                    if let Err(error) = self.observe_context() {
                        return self.result(RunStatus::Error, Some(error.to_string()), progress);
                    }
                }
            }
        }
        if self.is_aborted() {
            self.aborted(progress)
        } else {
            self.result(RunStatus::MaxSteps, None, progress)
        }
    }

    /// Replace the transcript with a locally summarized copy (the legacy path).
    ///
    /// An installed prefix indexes into the transcript this replaces, so it is dropped:
    /// keeping it would point the outgoing view at messages that no longer exist.
    fn apply_compaction(&mut self, mut messages: Vec<Message>) {
        self.compaction = None;
        if let Some(optimizer) = &mut self.optimizer {
            messages.retain(|message| !optimization::is_memory(message));
            if let Some(memory) = optimizer.refresh_after_discard() {
                let insert_at = messages
                    .iter()
                    .take_while(|m| m.role == Role::System)
                    .count();
                messages.insert(insert_at, memory);
            }
        }
        self.messages = messages;
    }

    fn system_prompt_tokens(&self) -> usize {
        match self.messages.first() {
            Some(message) if self.has_system_prompt && message.role == Role::System => {
                ContextCompactor::message_tokens(message)
            }
            _ => 0,
        }
    }

    /// Size of the installed prefix, which the next request carries instead of the
    /// transcript region it replaced.
    fn prefix_tokens(&self) -> usize {
        ContextCompactor::estimate_tokens(self.prefix_messages())
    }

    fn observe_context(&mut self) -> Result<(), crate::feedback::FeedbackError> {
        // Report what a request would actually carry: the system prompt, the installed
        // prefix, the retained tail and the queued messages.
        let current = self
            .system_prompt_tokens()
            .saturating_add(self.prefix_tokens())
            .saturating_add(ContextCompactor::estimate_tokens(
                &self.messages[self.retained_start()..],
            ))
            .saturating_add(
                self.pending
                    .iter()
                    .map(ContextCompactor::message_tokens)
                    .sum(),
            );
        let previous = std::mem::replace(&mut self.observed_tokens, current);
        if previous != current {
            self.runtime
                .feedback()
                .signal(FeedbackSignal::ContextLength {
                    session_id: self.session_id.clone(),
                    agent_id: self.agent_id.clone(),
                    previous,
                    current,
                })?;
        }
        Ok(())
    }

    fn collect_task_traffic(&mut self) {
        let inbox = self.runtime.inbox();
        self.pending.extend(Harness::collect_inbox(
            inbox,
            &self.session_id,
            &self.agent_id,
        ));
    }

    /// Generate one scheduled reminder when the interval is due. The store is the source
    /// of truth; a user change from the CLI resets the clock through the revision.
    fn refresh_task_reminder(&mut self) {
        let store = self.runtime.task_lists();
        let Ok(clock) = store.clock(&self.task_slot) else {
            return;
        };
        if self.task_list_seen != Some((clock.generation, clock.revision)) {
            self.task_list_seen = Some((clock.generation, clock.revision));
            self.task_list_steps = 0;
            // A reminder describes one exact revision. Keep completion notices: they are
            // events, not a snapshot of the list that may have changed under them.
            self.task_notes.retain(|note| {
                note.generation == clock.generation
                    && (note.kind == TaskListNoteKind::AutoCompleted
                        || note.revision == clock.revision)
            });
        }
        if clock.reminder_every_rounds == 0 {
            return;
        }
        if self
            .task_notes
            .iter()
            .any(|note| note.kind == TaskListNoteKind::Reminder)
        {
            return;
        }
        self.task_list_steps = self.task_list_steps.saturating_add(1);
        if self.task_list_steps < clock.reminder_every_rounds {
            return;
        }
        self.task_list_steps = 0;
        let Ok(Some(reminder)) = store.reminder(&self.task_slot) else {
            return;
        };
        self.runtime.inbox().publish_task_note(TaskListNotice {
            session_id: self.session_id.clone(),
            agent_id: self.agent_id.clone(),
            slot: self.task_slot.clone(),
            generation: reminder.generation,
            revision: reminder.revision,
            kind: TaskListNoteKind::Reminder,
            content: reminder.content,
        });
    }

    /// Drain low-priority task-list notes into the loop's own queue. They are not
    /// ordinary pending messages: the prompt places them after tool results and drops
    /// them first when the context budget is tight.
    fn collect_task_notes(&mut self) {
        let notices =
            Harness::collect_task_notes(self.runtime.inbox(), &self.session_id, &self.agent_id);
        if notices.is_empty() {
            return;
        }
        let Ok(clock) = self.runtime.task_lists().clock(&self.task_slot) else {
            return;
        };
        for notice in notices {
            if notice.slot != self.task_slot || notice.generation != clock.generation {
                continue;
            }
            if notice.kind == TaskListNoteKind::Reminder && notice.revision != clock.revision {
                continue;
            }
            if self.task_notes.iter().any(|note| {
                note.generation == notice.generation
                    && note.revision == notice.revision
                    && note.content == notice.content
            }) {
                continue;
            }
            self.task_notes.push_back(TaskNote {
                content: notice.content,
                generation: notice.generation,
                revision: notice.revision,
                kind: notice.kind,
            });
        }
        while self.task_notes.len() > 16 {
            self.task_notes.pop_front();
        }
    }

    fn publish_auto_completion(&self, batch: &crate::task_list::AutoCompletedBatch) {
        let mut content = String::from("[task list] auto-completed by criterion:");
        for task in &batch.tasks {
            content.push_str(&format!("\n- [{}] {}", task.id, task.content));
        }
        self.runtime.inbox().publish_task_note(TaskListNotice {
            session_id: self.session_id.clone(),
            agent_id: self.agent_id.clone(),
            slot: self.task_slot.clone(),
            generation: batch.generation,
            revision: batch.revision,
            kind: TaskListNoteKind::AutoCompleted,
            content,
        });
    }

    fn call_model(
        &self,
        prompt: &mut Prompt,
        token: &CancellationToken,
        sink: &mut Option<&mut EventSink<'_>>,
        draft: &mut Draft,
        retries: &mut usize,
    ) -> Result<(Reply, Option<String>, ToolDetail), ModelFailure> {
        let runtime = &self.runtime;
        let model = runtime.model();
        let manages_retries = model.manages_network_retries();
        let config = &self.config;
        let mut schemas = if let Some(optimizer) = &self.optimizer {
            optimizer.schemas().to_vec()
        } else {
            runtime
                .agent_tools(&self.session_id, &self.agent_id)
                .wire_schemas()
        };
        runtime.scope_subagent_schemas(&mut schemas, config);
        let network =
            if manages_retries {
                Some(runtime.network().map_err(|error| {
                    ModelFailure::new(ModelFailureKind::Fatal, error.to_string())
                })?)
            } else {
                None
            };
        // Cache identity is per conversation and agent: two agents can share a
        // session but never a prefix. The epoch is recomputed for every attempt
        // because `shrink` can rewrite the prefix before a retry.
        let cache_key = format!("{}:{}", self.session_id, self.agent_id);
        let mut attempts = 0;
        let mut compacted = false;
        loop {
            if token.is_cancelled() {
                return Err(ModelFailure::new(
                    ModelFailureKind::Fatal,
                    "model attempt cancelled",
                ));
            }
            let context = ModelContext {
                network,
                cancellation: token,
                cache: Some(CacheHint {
                    key: cache_key.as_str(),
                    epoch: cache_epoch(prompt.cache_head(), prompt.window_start(), &schemas),
                }),
            };
            let outcome = if let Some(on_event) = sink.as_deref_mut() {
                model.complete_with_deltas(
                    &prompt.messages,
                    &schemas,
                    config,
                    &context,
                    &mut |text| {
                        if token.is_cancelled() {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        if draft.sink_failed {
                            return Err(io::ErrorKind::BrokenPipe.into());
                        }
                        if text.is_empty() {
                            return Ok(());
                        }
                        draft.visible = true;
                        let result = on_event(RunStreamEvent::Delta {
                            turn_id: self.turn_id,
                            text,
                        });
                        draft.sink_failed = result.is_err();
                        result
                    },
                )
            } else {
                model.complete_with_context(&prompt.messages, &schemas, config, &context)
            };
            let error = match outcome {
                Ok(completion) => {
                    *retries = retries.saturating_add(completion.retries);
                    return Ok((completion.reply, completion.model, completion.tool_detail));
                }
                Err(error) => error,
            };
            *retries = retries.saturating_add(error.retries);
            if token.is_cancelled() || draft.visible || draft.sink_failed {
                return Err(error);
            }
            if error.kind == ModelFailureKind::ContextOverflow && !compacted {
                compacted = true;
                prompt.shrink(self);
            } else if error.kind != ModelFailureKind::Fatal
                && !manages_retries
                && attempts < config.max_retries
            {
                attempts += 1;
                *retries = retries.saturating_add(1);
                let delay = config
                    .retry_backoff_millis
                    .saturating_mul(1_u64 << attempts.min(4));
                wait_for_retry(token, Duration::from_millis(delay));
            } else {
                return Err(error);
            }
        }
    }

    fn aborted(&mut self, progress: Progress) -> RunResult {
        let reason = if self.cancellation.is_timed_out() {
            "timed out"
        } else {
            "aborted"
        };
        self.result(RunStatus::Aborted, Some(reason.into()), progress)
    }

    fn result(
        &mut self,
        status: RunStatus,
        error: Option<String>,
        progress: Progress,
    ) -> RunResult {
        // Every terminal path leaves the compaction lane clean: a reservation that this
        // run will never claim must not keep its place in the queue.
        self.discard_pending_compaction();
        if self.foreground {
            let outcome = match status {
                RunStatus::Completed => crate::inbox::TakeOutcome::Completed,
                RunStatus::MaxSteps => crate::inbox::TakeOutcome::StepLimit,
                RunStatus::Aborted => crate::inbox::TakeOutcome::Aborted,
                RunStatus::Error => crate::inbox::TakeOutcome::Error,
            };
            let text = error.clone().unwrap_or_else(|| progress.last_text.clone());
            self.runtime.inbox().publish_run_end(
                &self.session_id,
                &self.agent_id,
                self.turn_id,
                outcome,
                text,
            );
        }
        RunResult {
            status,
            session_id: self.session_id.clone(),
            agent_id: self.agent_id.clone(),
            output: if error.is_none() {
                progress.last_text
            } else {
                String::new()
            },
            error,
            steps: progress.steps,
            retries: progress.retries,
            usage: progress.usage,
            messages: self.messages.clone(),
            compactions: progress.compactions,
        }
    }
}

/// Fingerprint of everything that must stay stable for a provider prefix cache
/// to keep hitting: the system prompt, any installed compaction summary, the
/// first retained history position, and the tool schemas.
///
/// Appending to the transcript deliberately does not change it. Both the head
/// and the schemas are small; the transcript tail is never walked here.
fn cache_epoch(head: &[Message], window_start: usize, schemas: &[Value]) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    window_start.hash(&mut hasher);
    for message in head {
        let role = match message.role {
            Role::System => 0_u8,
            Role::User => 1,
            Role::Assistant => 2,
            Role::Tool => 3,
        };
        role.hash(&mut hasher);
        message.content.hash(&mut hasher);
        message.name.hash(&mut hasher);
        message.tool_call_id.hash(&mut hasher);
        for call in &message.tool_calls {
            call.id.hash(&mut hasher);
            call.kind.hash(&mut hasher);
            call.function.name.hash(&mut hasher);
            call.function.arguments.hash(&mut hasher);
        }
        if let Some(metadata) = &message.provider_metadata {
            metadata.to_string().hash(&mut hasher);
        }
    }
    for schema in schemas {
        schema.to_string().hash(&mut hasher);
    }
    hasher.finish()
}

fn wait_for_retry(token: &CancellationToken, delay: Duration) {
    if let Some(until) = Instant::now().checked_add(delay) {
        while !token.is_cancelled() {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(20)));
        }
    }
}
