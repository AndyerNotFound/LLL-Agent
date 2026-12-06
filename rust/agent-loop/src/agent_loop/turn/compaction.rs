//! The compaction pass a foreground run performs between tool batches.
//!
//! A compaction is decided when a reply arrives and executed once the tool batch that
//! reply asked for has finished. The reservation therefore exists while tools run: it
//! keeps the lane's accounting honest about a pass that is already committed to, while
//! still admitting unrelated work.
//!
//! The pass never edits the transcript. It asks the upstream model for a summary of
//! everything the outgoing view would otherwise have to carry, installs that summary as
//! the new prefix, and records where the retained tail starts. The run then continues
//! from the same step budget, so a caller sees one uninterrupted `run`.

use crate::agent_loop::AgentLoop;
use crate::compaction::{Compaction, CompactionPlanner, CompactionPolicy, CompactionReport};
use crate::config::AgentConfig;
use crate::context_compactor::ContextCompactor;
use crate::model::{Message, ModelContext, ModelFailure, ModelFailureKind, Role};
use crate::optimization;
use crate::outbox::{OutboxRequest, OutboxReservation};

/// A compaction the run has committed to but not performed yet.
pub(crate) struct PendingCompaction {
    pub(crate) reservation: OutboxReservation,
    pub(crate) policy: CompactionPolicy,
    pub(crate) prompt_tokens: usize,
}

impl AgentLoop {
    /// Queue a compaction behind the tool batch this reply asked for.
    ///
    /// Returns false when a compaction is already pending: that reservation already
    /// covers the transcript, and a second one would summarize the same messages twice.
    pub(crate) fn queue_compaction(
        &mut self,
        policy: CompactionPolicy,
        prompt_tokens: usize,
    ) -> bool {
        if self.pending_compaction.is_some() {
            return false;
        }
        let request = OutboxRequest::compaction(format!("{}:{}", self.session_id, self.agent_id))
            .with_owner(self.session_id.as_str(), self.agent_id.as_str());
        self.pending_compaction = Some(PendingCompaction {
            reservation: self.runtime.outbox().reserve(request),
            policy,
            prompt_tokens,
        });
        true
    }

    /// Run the queued compaction, if any. Called after a tool batch has finished.
    pub(crate) fn run_pending_compaction(
        &mut self,
        config: &AgentConfig,
    ) -> Result<Option<CompactionReport>, String> {
        let Some(pending) = self.pending_compaction.take() else {
            return Ok(None);
        };
        let PendingCompaction {
            reservation,
            policy,
            prompt_tokens,
        } = pending;
        // The lane admits one compaction at a time; claiming blocks only when another
        // agent is already summarizing, never behind a tool body. A cancelled run must
        // not start a summarization it would abandon halfway.
        if self.cancellation.is_cancelled() {
            let _ = reservation.withdraw();
            return Ok(None);
        }
        let _permit = reservation
            .claim(&self.cancellation)
            .map_err(|error| error.message("compaction"))?;
        let Some(compaction) = self.summarize(config, policy, prompt_tokens)? else {
            // The retention rule would keep everything the request already sends, so
            // there is nothing to replace and no summary to pay for.
            return Ok(None);
        };
        let report = compaction.report.clone();
        self.compaction = Some(compaction);
        if let Some(optimizer) = &mut self.optimizer {
            // The transcript the optimizer learned from is no longer what the provider
            // sees, so its next goal trace starts a new segment.
            optimizer.mark_history_gap();
        }
        Ok(Some(report))
    }

    /// Drop a reservation the run will not use, for example because it is aborting.
    pub(crate) fn discard_pending_compaction(&mut self) {
        if let Some(pending) = self.pending_compaction.take() {
            let _ = pending.reservation.withdraw();
        }
    }

    fn summarize(
        &self,
        config: &AgentConfig,
        policy: CompactionPolicy,
        prompt_tokens: usize,
    ) -> Result<Option<Compaction>, String> {
        // The head is replayed into the summarization request, so it must be the system
        // prompt and nothing else.
        let head_len = if self.has_system_prompt
            && self
                .messages
                .first()
                .is_some_and(|message| message.role == Role::System)
        {
            1
        } else {
            0
        };
        // `retained_start` is already clamped to the transcript length, and `cut` is at
        // most `messages.len()`, so both slices below are in range by construction.
        let retained_start = self.retained_start().min(self.messages.len());
        let cut = CompactionPlanner::cut(&self.messages, policy.retain, head_len);
        if cut <= retained_start {
            return Ok(None);
        }
        // A previous prefix stands in for everything before `retained_start`, so it is
        // part of the region this pass replaces.
        let mut region = self.prefix_messages().to_vec();
        region.extend_from_slice(&self.messages[retained_start..cut]);
        let head = &self.messages[..head_len];
        let budget = config
            .context_token_limit
            .saturating_sub(ContextCompactor::estimate_tokens(head));
        let request = CompactionPlanner::summary_request(head, &region, budget);
        let text = self.complete_summary(&request)?;
        let mut prefix = vec![CompactionPlanner::summary_message(&text)];
        // Learned optimizer memory is state, not history: it survives the region it was
        // derived from instead of being summarized away.
        for message in &region {
            if optimization::is_memory(message) {
                prefix.push(message.clone());
            }
        }
        let summary_tokens = prefix
            .iter()
            .map(ContextCompactor::message_tokens)
            .sum::<usize>();
        Ok(Some(Compaction {
            tail_start: cut,
            prefix,
            report: CompactionReport {
                threshold_tokens: policy.threshold_tokens,
                retain: policy.retain,
                prompt_tokens,
                summarized_messages: region.len(),
                retained_messages: self.messages.len().saturating_sub(cut),
                summary_tokens,
            },
        }))
    }

    /// One non-streaming, tool-free completion that produces the summary text.
    fn complete_summary(&self, request: &[Message]) -> Result<String, String> {
        let runtime = &self.runtime;
        let model = runtime.model();
        let network = if model.manages_network_retries() {
            Some(runtime.network().map_err(|error| error.to_string())?)
        } else {
            None
        };
        let context = ModelContext {
            network,
            cancellation: &self.cancellation,
            // The summary is a different prompt; pinning it to the conversation's
            // epoch would only evict the live pin.
            cache: None,
        };
        let completion = model
            .complete_with_context(request, &[], &self.config, &context)
            .map_err(summary_failure)?;
        let text = completion.reply.message.text().trim().to_string();
        if text.is_empty() {
            return Err("compaction produced no summary".into());
        }
        Ok(text)
    }
}

fn summary_failure(failure: ModelFailure) -> String {
    // Never surface provider detail: a compaction failure is reported by kind only.
    match failure.kind {
        ModelFailureKind::ContextOverflow => {
            "compaction request exceeded the model context window".into()
        }
        ModelFailureKind::RateLimit => "compaction was rate limited by the provider".into(),
        ModelFailureKind::Transient => "compaction request failed transiently".into(),
        ModelFailureKind::Fatal => "compaction request failed".into(),
    }
}
