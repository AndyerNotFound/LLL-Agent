mod prompt;
mod tools;

use super::{AgentLoop, RunResult, RunStatus};
use crate::context_compactor::ContextCompactor;
use crate::feedback::FeedbackSignal;
use crate::harness::Harness;
use crate::inbox::{AttemptBlocked, AttemptVerdict};
use crate::model::{Message, ModelContext, ModelFailure, ModelFailureKind, Reply, Role, Usage};
use crate::optimization;
use crate::tool::{CancellationToken, ToolContext};
use prompt::Prompt;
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
            if let Err(error) = self.observe_context() {
                return self.result(RunStatus::Error, Some(error.to_string()), progress);
            }
            let budget = config
                .context_token_limit
                .saturating_sub(self.system_prompt_tokens());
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
            let reply = match reply {
                Ok(reply) => reply,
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
                self.run_tool_batch(&context, &calls);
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
            } else if self.observed_tokens > config.context_token_limit
                && !(runtime.active_background_count() > 0 && self.foreground)
            {
                if let Some(compacted) =
                    ContextCompactor::discard_history(&self.messages, config, 0)
                {
                    self.apply_compaction(compacted);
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

    fn apply_compaction(&mut self, mut messages: Vec<Message>) {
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
        if self.has_system_prompt {
            ContextCompactor::message_tokens(&self.messages[0])
        } else {
            0
        }
    }

    fn observe_context(&mut self) -> Result<(), crate::feedback::FeedbackError> {
        let current = ContextCompactor::estimate_tokens(&self.messages).saturating_add(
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

    fn call_model(
        &self,
        prompt: &mut Prompt,
        token: &CancellationToken,
        sink: &mut Option<&mut EventSink<'_>>,
        draft: &mut Draft,
        retries: &mut usize,
    ) -> Result<Reply, ModelFailure> {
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
        let context = ModelContext {
            network,
            cancellation: token,
        };
        let mut attempts = 0;
        let mut compacted = false;
        loop {
            if token.is_cancelled() {
                return Err(ModelFailure::new(
                    ModelFailureKind::Fatal,
                    "model attempt cancelled",
                ));
            }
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
                    return Ok(completion.reply);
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

    fn aborted(&self, progress: Progress) -> RunResult {
        let reason = if self.cancellation.is_timed_out() {
            "timed out"
        } else {
            "aborted"
        };
        self.result(RunStatus::Aborted, Some(reason.into()), progress)
    }

    fn result(&self, status: RunStatus, error: Option<String>, progress: Progress) -> RunResult {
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
        }
    }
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
