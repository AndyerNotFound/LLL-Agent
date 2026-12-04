use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use uuid::Uuid;

use crate::{
    HistoryMessage, InboxConfig, InboxError, MessageKind, ReplyStatus, ToolCallId, ToolMode,
    ToolOutcome, ToolRejection, ToolRequest,
    model::validate_identifier,
    staging::{PayloadText, SpillFile, StagedMessage, Submission},
};

#[derive(Default)]
pub(crate) struct Charge {
    messages: usize,
    bytes: usize,
    resident_bytes: usize,
}

impl Charge {
    fn add_slot(&mut self, bytes: usize) -> Result<(), InboxError> {
        self.messages = self.messages.checked_add(1).ok_or(InboxError::Full)?;
        self.bytes = self.bytes.checked_add(bytes).ok_or(InboxError::Full)?;
        Ok(())
    }
}

pub(crate) struct Batch {
    pub messages: Vec<HistoryMessage>,
    pub charge: Charge,
    spills: Vec<(usize, SpillFile)>,
}

impl Batch {
    fn new() -> Self {
        Self {
            messages: Vec::new(),
            charge: Charge::default(),
            spills: Vec::new(),
        }
    }

    fn push(&mut self, staged: StagedMessage, bytes: usize) {
        self.charge.resident_bytes += staged.memory_bytes();
        self.charge.messages += 1;
        self.charge.bytes += bytes;
        if let Some(spill) = staged.spill {
            self.spills.push((self.messages.len(), spill));
        }
        self.messages.push(staged.message);
    }

    pub fn load_spills(&mut self) -> Result<(), InboxError> {
        for (index, spill) in &mut self.spills {
            self.messages[*index].payload = spill.read()?;
        }
        Ok(())
    }

    pub fn unload_spills(&mut self) {
        for (index, _) in &self.spills {
            self.messages[*index].payload = "".into();
        }
    }

    pub fn into_parts(self) -> (Vec<HistoryMessage>, Charge) {
        drop(self.spills);
        (self.messages, self.charge)
    }
}

enum ReplyState {
    Waiting,
    WritingSpill,
    Ready(StagedMessage),
}

struct ReplySlot {
    bytes: usize,
    state: ReplyState,
}

impl ReplySlot {
    fn new(bytes: usize) -> Self {
        Self {
            bytes,
            state: ReplyState::Waiting,
        }
    }

    fn take_ready(&mut self) -> StagedMessage {
        let ReplyState::Ready(message) = std::mem::replace(&mut self.state, ReplyState::Waiting)
        else {
            unreachable!("ready reply slot");
        };
        message
    }
}

// A detached call keeps its result reservation after its provider receipt is consumed.
enum Receipt {
    Pending,
    Ready(StagedMessage),
    Taken,
}

enum Replies {
    Blocking(ReplySlot),
    Detached {
        receipt: Receipt,
        result: Option<ReplySlot>,
    },
}

struct Call {
    id: ToolCallId,
    deadline: Instant,
    replies: Replies,
    // A job owns the launch decision; finish_step must not reject its pending approval.
    managed_dispatch: bool,
    // Admission is a one-shot decision, linearized with close and expiry by the queue lock.
    started: bool,
}

impl Call {
    fn needs_completion(&self) -> bool {
        match &self.replies {
            Replies::Blocking(slot)
            | Replies::Detached {
                result: Some(slot), ..
            } => matches!(slot.state, ReplyState::Waiting),
            Replies::Detached { result: None, .. } => false,
        }
    }

    fn provider_reply_ready(&self) -> bool {
        match &self.replies {
            Replies::Blocking(slot) => matches!(slot.state, ReplyState::Ready(_)),
            Replies::Detached { receipt, .. } => matches!(receipt, Receipt::Ready(_)),
        }
    }

    fn completion_slot(&mut self) -> Result<(&mut ReplySlot, bool), InboxError> {
        match &mut self.replies {
            Replies::Blocking(slot) => Ok((slot, false)),
            Replies::Detached {
                result: Some(slot), ..
            } => Ok((slot, true)),
            Replies::Detached { result: None, .. } => Err(InboxError::InactiveCall),
        }
    }
}

// A spill reservation occupies its FIFO position while the producer writes the file.
enum UserSlot {
    Writing { id: Uuid, bytes: usize },
    Ready(StagedMessage),
}

pub(crate) struct Queue {
    config: InboxConfig,
    spill_dir: Arc<Path>,
    usage: Charge,
    users: VecDeque<UserSlot>,
    ordered_calls: Vec<Uuid>,
    calls: HashMap<Uuid, Call>,
    background: VecDeque<(Uuid, Instant)>,
}

impl Queue {
    pub fn new(config: InboxConfig, spill_dir: Arc<Path>) -> Self {
        Self {
            config,
            spill_dir,
            usage: Charge::default(),
            users: VecDeque::new(),
            ordered_calls: Vec::new(),
            calls: HashMap::new(),
            background: VecDeque::new(),
        }
    }

    pub fn has_provider_batch(&self) -> bool {
        !self.ordered_calls.is_empty()
    }

    pub fn argument_budget(&self) -> usize {
        self.config.max_payload_bytes
    }

    fn reserve(&mut self, charge: Charge) -> Result<(), InboxError> {
        if charge.messages > self.config.max_messages - self.usage.messages
            || charge.bytes > self.config.max_payload_bytes - self.usage.bytes
        {
            return Err(InboxError::Full);
        }
        self.usage.messages += charge.messages;
        self.usage.bytes += charge.bytes;
        self.usage.resident_bytes += charge.resident_bytes;
        Ok(())
    }

    pub fn release(&mut self, charge: Charge) {
        self.usage.messages -= charge.messages;
        self.usage.bytes -= charge.bytes;
        self.usage.resident_bytes -= charge.resident_bytes;
    }

    fn free_memory(&self) -> usize {
        self.config
            .max_in_memory_bytes
            .saturating_sub(self.usage.resident_bytes)
    }

    pub fn submit_user<'a>(
        &mut self,
        payload: &'a str,
    ) -> Result<Submission<'a, Uuid>, InboxError> {
        let in_memory = payload.len() <= self.free_memory();
        self.reserve(Charge {
            messages: 1,
            bytes: payload.len(),
            resident_bytes: if in_memory { payload.len() } else { 0 },
        })?;
        let text = PayloadText::new(payload);
        if in_memory {
            let message = StagedMessage::resident(MessageKind::UserInput, text);
            let id = message.message.id;
            self.users.push_back(UserSlot::Ready(message));
            return Ok(Submission::Ready(id));
        }
        let id = Uuid::new_v4();
        self.users.push_back(UserSlot::Writing {
            id,
            bytes: payload.len(),
        });
        Ok(Submission::Spill {
            token: id,
            directory: self.spill_dir.clone(),
            text,
        })
    }

    pub fn finish_user_spill(
        &mut self,
        id: Uuid,
        spill: Result<SpillFile, InboxError>,
    ) -> Result<Uuid, InboxError> {
        let (index, bytes) = self
            .users
            .iter()
            .enumerate()
            .find_map(|(index, slot)| match slot {
                UserSlot::Writing { id: token, bytes } if *token == id => Some((index, *bytes)),
                _ => None,
            })
            .expect("reserved user spill");
        match spill {
            Ok(spill) => {
                let message = StagedMessage::spilled(id, MessageKind::UserInput, spill);
                self.users[index] = UserSlot::Ready(message);
                Ok(id)
            }
            Err(error) => {
                self.users.remove(index);
                self.release(Charge {
                    messages: 1,
                    bytes,
                    resident_bytes: 0,
                });
                Err(error)
            }
        }
    }

    pub fn open_batch(
        &mut self,
        requests: &[ToolRequest<'_>],
    ) -> Result<Vec<ToolCallId>, InboxError> {
        if requests.is_empty() {
            return Err(InboxError::EmptyBatch);
        }
        if requests.len() > self.config.max_messages - self.usage.messages {
            return Err(InboxError::Full);
        }
        let mut provider_ids = HashSet::with_capacity(requests.len());
        let mut charge = Charge::default();
        let now = Instant::now();
        let output_limit = self.config.max_tool_output_bytes;
        let mut deadlines = Vec::with_capacity(requests.len());
        for request in requests {
            validate_identifier(request.provider_call_id)?;
            if !provider_ids.insert(request.provider_call_id) {
                return Err(InboxError::DuplicateProviderCallId);
            }
            if request.timeout.is_zero() {
                return Err(InboxError::InvalidTimeout);
            }
            deadlines.push(
                now.checked_add(request.timeout)
                    .ok_or(InboxError::InvalidTimeout)?,
            );
            match request.mode {
                ToolMode::Blocking { reply_bytes } => {
                    charge.add_slot(reply_bytes.min(output_limit))?;
                }
                ToolMode::Detached { completion_bytes } => {
                    charge.add_slot(0)?;
                    charge.add_slot(completion_bytes.min(output_limit))?;
                }
            }
        }
        self.reserve(charge)?;

        Ok(requests
            .iter()
            .zip(deadlines)
            .map(|(request, deadline)| {
                let id = ToolCallId {
                    uid: Uuid::new_v4(),
                    provider_id: request.provider_call_id.into(),
                };
                let replies = match request.mode {
                    ToolMode::Blocking { reply_bytes } => {
                        Replies::Blocking(ReplySlot::new(reply_bytes.min(output_limit)))
                    }
                    ToolMode::Detached { completion_bytes } => Replies::Detached {
                        receipt: Receipt::Pending,
                        result: Some(ReplySlot::new(completion_bytes.min(output_limit))),
                    },
                };
                self.ordered_calls.push(id.uid);
                self.calls.insert(
                    id.uid,
                    Call {
                        id: id.clone(),
                        deadline,
                        replies,
                        managed_dispatch: false,
                        started: false,
                    },
                );
                id
            })
            .collect())
    }

    pub fn ensure_active(&self, uid: Uuid) -> Result<(), InboxError> {
        let call = self.calls.get(&uid).ok_or(InboxError::InactiveCall)?;
        if Instant::now() >= call.deadline || call.started || !call.needs_completion() {
            return Err(InboxError::InactiveCall);
        }
        Ok(())
    }

    pub fn deadline(&self, uid: Uuid) -> Result<Instant, InboxError> {
        self.ensure_active(uid)?;
        Ok(self.calls[&uid].deadline)
    }

    pub fn defer_dispatch(&mut self, uid: Uuid) -> Result<(), InboxError> {
        self.ensure_active(uid)?;
        self.calls
            .get_mut(&uid)
            .expect("active call")
            .managed_dispatch = true;
        Ok(())
    }

    pub fn start(&mut self, uid: Uuid) -> Result<(), InboxError> {
        self.ensure_active(uid)?;
        if matches!(self.calls[&uid].replies, Replies::Detached { .. }) {
            self.record_dispatch(uid, true)?;
        }
        self.calls.get_mut(&uid).expect("active call").started = true;
        Ok(())
    }

    pub fn reject(&mut self, uid: Uuid, reason: ToolRejection) -> Result<(), InboxError> {
        self.ensure_active(uid)?;
        self.finish_unstarted(uid, ReplyStatus::Rejected(reason))
    }

    // Rejection/expiry before a detached launch replaces both reserved events with
    // one provider reply. Its typed status carries the reason without storing arguments.
    fn finish_unstarted(&mut self, uid: Uuid, status: ReplyStatus) -> Result<(), InboxError> {
        let call = self.calls.get_mut(&uid).ok_or(InboxError::InactiveCall)?;
        if call.started {
            return Err(InboxError::InactiveCall);
        }
        let message = StagedMessage::empty(MessageKind::ToolReply {
            call: call.id.clone(),
            status,
        });
        let released = match &mut call.replies {
            Replies::Blocking(slot) if matches!(slot.state, ReplyState::Waiting) => {
                slot.state = ReplyState::Ready(message);
                None
            }
            Replies::Detached { receipt, result }
                if matches!(receipt, Receipt::Pending)
                    && result
                        .as_ref()
                        .is_some_and(|slot| matches!(slot.state, ReplyState::Waiting)) =>
            {
                *receipt = Receipt::Ready(message);
                let slot = result.take().expect("unstarted result reservation");
                Some(Charge {
                    messages: 1,
                    bytes: slot.bytes,
                    resident_bytes: 0,
                })
            }
            _ => return Err(InboxError::InactiveCall),
        };
        if let Some(charge) = released {
            self.release(charge);
        }
        Ok(())
    }

    pub fn record_dispatch(&mut self, uid: Uuid, accepted: bool) -> Result<(), InboxError> {
        let call = self.calls.get_mut(&uid).ok_or(InboxError::InactiveCall)?;
        let Replies::Detached { receipt, result } = &mut call.replies else {
            return Err(InboxError::UnexpectedDispatchReceipt);
        };
        if !matches!(receipt, Receipt::Pending) {
            return Err(InboxError::DuplicateReply);
        }
        // A completion being staged also confirms the launch.
        let dispatched = accepted
            || result
                .as_ref()
                .is_some_and(|slot| !matches!(slot.state, ReplyState::Waiting));
        let status = if dispatched {
            ReplyStatus::Dispatched
        } else {
            ReplyStatus::DispatchFailed
        };
        *receipt = Receipt::Ready(StagedMessage::empty(MessageKind::ToolReply {
            call: call.id.clone(),
            status,
        }));
        if !dispatched && let Some(slot) = result.take() {
            self.release(Charge {
                messages: 1,
                bytes: slot.bytes,
                resident_bytes: 0,
            });
        }
        Ok(())
    }

    pub fn finish_dispatch(&mut self) {
        let unconfirmed: Vec<_> = self
            .ordered_calls
            .iter()
            .copied()
            .filter(|uid| {
                !self.calls[uid].managed_dispatch
                    && matches!(
                        self.calls[uid].replies,
                        Replies::Detached {
                            receipt: Receipt::Pending,
                            ..
                        }
                    )
            })
            .collect();
        for uid in unconfirmed {
            self.record_dispatch(uid, false)
                .expect("unconfirmed detached call");
        }
    }

    pub fn submit_completion<'a>(
        &mut self,
        uid: Uuid,
        outcome: ToolOutcome,
        payload: &'a str,
    ) -> Result<Submission<'a, ()>, InboxError> {
        let free_memory = self.free_memory();
        let output_limit = self.config.max_tool_output_bytes;
        let call = self.calls.get_mut(&uid).ok_or(InboxError::InactiveCall)?;
        let now = Instant::now();
        if now >= call.deadline {
            return Err(InboxError::InactiveCall);
        }
        let id = call.id.clone();
        let (slot, background) = call.completion_slot()?;
        if !matches!(slot.state, ReplyState::Waiting) {
            return Err(InboxError::DuplicateReply);
        }
        if slot.bytes < output_limit && payload.len() > slot.bytes {
            return Err(InboxError::PayloadTooLarge);
        }
        let text = PayloadText::capped(payload, output_limit);
        if text.len() > free_memory {
            // The result arrived before its deadline. If the write fails, the
            // slot returns to Waiting and the receiver can time it out.
            slot.state = ReplyState::WritingSpill;
            return Ok(Submission::Spill {
                token: uid,
                directory: self.spill_dir.clone(),
                text,
            });
        }
        let kind = result_kind(id, outcome, background);
        slot.state = ReplyState::Ready(StagedMessage::resident(kind, text));
        self.usage.resident_bytes += text.len();
        if background {
            self.background.push_back((uid, now));
        }
        Ok(Submission::Ready(()))
    }

    pub fn finish_completion_spill(
        &mut self,
        uid: Uuid,
        outcome: ToolOutcome,
        spill: Result<SpillFile, InboxError>,
    ) -> Result<(), InboxError> {
        let call = self.calls.get_mut(&uid).ok_or(InboxError::InactiveCall)?;
        let id = call.id.clone();
        let (slot, background) = call.completion_slot()?;
        if !matches!(slot.state, ReplyState::WritingSpill) {
            return Err(InboxError::InactiveCall);
        }
        let spill = match spill {
            Ok(spill) => spill,
            Err(error) => {
                slot.state = ReplyState::Waiting;
                return Err(error);
            }
        };
        let kind = result_kind(id, outcome, background);
        slot.state = ReplyState::Ready(StagedMessage::spilled(Uuid::new_v4(), kind, spill));
        if background {
            self.background.push_back((uid, Instant::now()));
        }
        Ok(())
    }

    fn expire(&mut self, now: Instant) {
        let mut expired: Vec<_> = self
            .calls
            .values()
            .filter(|call| call.deadline <= now && call.needs_completion())
            .map(|call| (call.deadline, call.id.uid))
            .collect();
        expired.sort_unstable();
        for (_, uid) in expired {
            if matches!(
                self.calls[&uid].replies,
                Replies::Detached {
                    receipt: Receipt::Pending,
                    ..
                }
            ) && self.calls[&uid].managed_dispatch
            {
                self.finish_unstarted(uid, ReplyStatus::Completed(ToolOutcome::TimedOut))
                    .expect("expired unstarted detached call");
                continue;
            }
            let call = self.calls.get_mut(&uid).expect("expired pending call");
            let id = call.id.clone();
            let (slot, background) = call.completion_slot().expect("reserved timeout reply");
            let kind = result_kind(id, ToolOutcome::TimedOut, background);
            slot.state = ReplyState::Ready(StagedMessage::empty(kind));
            if background {
                self.background.push_back((uid, now));
            }
        }
    }

    pub fn next_wait(&self, now: Instant) -> Option<Duration> {
        let tool_wait = self
            .calls
            .values()
            .filter(|call| call.needs_completion())
            .map(|call| call.deadline.saturating_duration_since(now))
            .min();
        let promotion_wait = if self.has_provider_batch() {
            None
        } else {
            self.background_wait(now)
        };
        tool_wait.into_iter().chain(promotion_wait).min()
    }

    fn background_wait(&self, now: Instant) -> Option<Duration> {
        self.background.front().map(|&(_, arrived)| {
            if self.users.is_empty() {
                Duration::ZERO
            } else {
                self.config
                    .promote_background_after
                    .saturating_sub(now.saturating_duration_since(arrived))
            }
        })
    }

    pub fn take_next(&mut self, now: Instant) -> Option<Batch> {
        self.expire(now);
        if self.has_provider_batch() {
            return self.take_provider_batch();
        }
        let take_background = self
            .background_wait(now)
            .is_some_and(|remaining| remaining.is_zero());
        let mut batch = Batch::new();
        if take_background {
            let (uid, _) = self.background.pop_front().expect("ready background event");
            let call = self.calls.remove(&uid).expect("registered background call");
            let Replies::Detached {
                result: Some(mut slot),
                receipt: Receipt::Taken,
            } = call.replies
            else {
                unreachable!("background event was selected before its provider receipt");
            };
            batch.push(slot.take_ready(), slot.bytes);
        } else if matches!(self.users.front(), Some(UserSlot::Ready(_))) {
            let Some(UserSlot::Ready(message)) = self.users.pop_front() else {
                unreachable!("ready user input");
            };
            let bytes = message.payload_bytes();
            batch.push(message, bytes);
        } else {
            return None;
        }
        Some(batch)
    }

    fn take_provider_batch(&mut self) -> Option<Batch> {
        if !self
            .ordered_calls
            .iter()
            .all(|uid| self.calls[uid].provider_reply_ready())
        {
            return None;
        }
        let mut batch = Batch::new();
        for uid in self.ordered_calls.drain(..) {
            let mut call = self.calls.remove(&uid).expect("registered provider call");
            match &mut call.replies {
                Replies::Blocking(slot) => batch.push(slot.take_ready(), slot.bytes),
                Replies::Detached { receipt, result } => {
                    let Receipt::Ready(message) = std::mem::replace(receipt, Receipt::Taken) else {
                        unreachable!("provider receipt is ready");
                    };
                    batch.push(message, 0);
                    if result.is_some() {
                        self.calls.insert(uid, call);
                    }
                }
            }
        }
        Some(batch)
    }
}

fn result_kind(call: ToolCallId, outcome: ToolOutcome, background: bool) -> MessageKind {
    if background {
        MessageKind::BackgroundResult { call, outcome }
    } else {
        MessageKind::ToolReply {
            call,
            status: ReplyStatus::Completed(outcome),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_detached_approval_survives_finish_step_and_releases_on_rejection() {
        let mut queue = Queue::new(InboxConfig::default(), std::env::temp_dir().into());
        let calls = queue
            .open_batch(&[ToolRequest {
                provider_call_id: "needs-approval",
                mode: ToolMode::Detached {
                    completion_bytes: 64,
                },
                timeout: Duration::from_secs(30),
            }])
            .unwrap();
        let uid = calls[0].uid;
        queue.defer_dispatch(uid).unwrap();
        queue.finish_dispatch();
        assert!(queue.take_next(Instant::now()).is_none());
        assert_eq!(queue.usage.messages, 2);
        assert_eq!(queue.usage.bytes, 64);

        queue.reject(uid, ToolRejection::ApprovalDenied).unwrap();
        assert_eq!(queue.usage.messages, 1);
        assert_eq!(queue.usage.bytes, 0);
        let batch = queue.take_next(Instant::now()).unwrap();
        assert_eq!(batch.messages.len(), 1);
        assert!(matches!(
            batch.messages[0].kind,
            MessageKind::ToolReply {
                status: ReplyStatus::Rejected(ToolRejection::ApprovalDenied),
                ..
            }
        ));
        queue.release(batch.charge);
        assert!(queue.take_next(Instant::now()).is_none());
        assert_eq!(queue.usage.messages, 0);
        assert_eq!(queue.usage.resident_bytes, 0);
    }

    #[test]
    fn an_unstarted_managed_detached_timeout_produces_one_terminal_provider_reply() {
        let mut queue = Queue::new(InboxConfig::default(), std::env::temp_dir().into());
        let calls = queue
            .open_batch(&[ToolRequest {
                provider_call_id: "never-approved",
                mode: ToolMode::Detached {
                    completion_bytes: 64,
                },
                timeout: Duration::from_secs(30),
            }])
            .unwrap();
        let uid = calls[0].uid;
        queue.defer_dispatch(uid).unwrap();
        queue.finish_dispatch();
        let deadline = queue.calls[&uid].deadline;
        let batch = queue.take_next(deadline).unwrap();
        assert_eq!(batch.messages.len(), 1);
        assert!(matches!(
            batch.messages[0].kind,
            MessageKind::ToolReply {
                status: ReplyStatus::Completed(ToolOutcome::TimedOut),
                ..
            }
        ));
        assert_eq!(queue.usage.messages, 1);
        assert_eq!(queue.usage.bytes, 0);
        queue.release(batch.charge);
        assert!(queue.take_next(deadline).is_none());
        assert_eq!(queue.usage.messages, 0);
        assert_eq!(queue.start(uid), Err(InboxError::InactiveCall));
    }

    #[test]
    fn handler_admission_is_single_use_and_cannot_be_replaced_by_a_rejection() {
        let mut queue = Queue::new(InboxConfig::default(), std::env::temp_dir().into());
        let calls = queue
            .open_batch(&[ToolRequest {
                provider_call_id: "run-once",
                mode: ToolMode::Blocking { reply_bytes: 64 },
                timeout: Duration::from_secs(30),
            }])
            .unwrap();
        let uid = calls[0].uid;
        queue.defer_dispatch(uid).unwrap();
        queue.start(uid).unwrap();
        assert_eq!(queue.start(uid), Err(InboxError::InactiveCall));
        assert_eq!(
            queue.reject(uid, ToolRejection::ApprovalDenied),
            Err(InboxError::InactiveCall)
        );
        assert!(matches!(
            queue.submit_completion(uid, ToolOutcome::Succeeded, "done"),
            Ok(Submission::Ready(()))
        ));
        let batch = queue.take_next(Instant::now()).unwrap();
        assert!(matches!(
            batch.messages[0].kind,
            MessageKind::ToolReply {
                status: ReplyStatus::Completed(ToolOutcome::Succeeded),
                ..
            }
        ));
        queue.release(batch.charge);
        assert_eq!(queue.usage.messages, 0);
        assert_eq!(queue.usage.bytes, 0);
        assert_eq!(queue.usage.resident_bytes, 0);
    }

    #[test]
    fn default_memory_budget_counts_all_staged_payloads_until_commit() {
        const DEFAULT_MEMORY_LIMIT: usize = 8 * 1024 * 1024;

        let config = InboxConfig::default();
        assert_eq!(config.max_in_memory_bytes, DEFAULT_MEMORY_LIMIT);
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::new(config, dir.path().into());
        let half = "x".repeat(DEFAULT_MEMORY_LIMIT / 2);
        let Submission::Ready(first) = queue.submit_user(&half).unwrap() else {
            panic!("the first half fits in memory");
        };
        let Submission::Ready(second) = queue.submit_user(&half).unwrap() else {
            panic!("the second half fits at the limit");
        };
        let now = Instant::now();
        let batch = queue.take_next(now).unwrap();
        assert_eq!(batch.messages[0].id, first);
        assert_eq!(queue.usage.resident_bytes, DEFAULT_MEMORY_LIMIT);
        let Submission::Spill {
            token,
            directory,
            text,
        } = queue.submit_user("z").unwrap()
        else {
            panic!("one more byte must spill while the first delivery is uncommitted");
        };
        let spill = SpillFile::write(&directory, text);
        assert_eq!(queue.finish_user_spill(token, spill), Ok(token));
        assert_eq!(queue.usage.resident_bytes, DEFAULT_MEMORY_LIMIT);
        assert_eq!(queue.usage.bytes, DEFAULT_MEMORY_LIMIT + 1);

        let (_, charge) = batch.into_parts();
        queue.release(charge);
        assert!(matches!(
            queue.submit_user("z").unwrap(),
            Submission::Ready(_)
        ));
        let (messages, charge) = queue.take_next(now).unwrap().into_parts();
        assert_eq!(messages[0].id, second);
        queue.release(charge);
        let mut spilled = queue.take_next(now).unwrap();
        assert_eq!(spilled.messages[0].id, token);
        assert!(spilled.messages[0].payload.is_empty());
        spilled.load_spills().unwrap();
        assert_eq!(spilled.messages[0].payload.as_ref(), "z");
        let (_, charge) = spilled.into_parts();
        queue.release(charge);
        assert_eq!(queue.usage.resident_bytes, 1);
    }

    #[test]
    fn fifo_holds_when_a_later_user_spill_finishes_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::new(
            InboxConfig {
                max_in_memory_bytes: 0,
                ..InboxConfig::default()
            },
            dir.path().into(),
        );
        let Submission::Spill {
            token: first,
            directory,
            text: first_text,
        } = queue.submit_user("first").unwrap()
        else {
            panic!("expected first spill");
        };
        let Submission::Spill {
            token: second,
            text: second_text,
            ..
        } = queue.submit_user("second").unwrap()
        else {
            panic!("expected second spill");
        };
        let second_file = SpillFile::write(&directory, second_text);
        queue.finish_user_spill(second, second_file).unwrap();
        let now = Instant::now();
        assert!(queue.take_next(now).is_none());
        let first_file = SpillFile::write(&directory, first_text);
        queue.finish_user_spill(first, first_file).unwrap();
        for (id, text) in [(first, "first"), (second, "second")] {
            let mut batch = queue.take_next(now).unwrap();
            batch.load_spills().unwrap();
            let (messages, charge) = batch.into_parts();
            queue.release(charge);
            assert_eq!(messages[0].id, id);
            assert_eq!(messages[0].payload.as_ref(), text);
        }
        assert!(queue.take_next(now).is_none());
        assert_eq!(queue.usage.bytes, 0);
    }

    #[test]
    fn failing_a_spill_restores_the_tool_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::new(
            InboxConfig {
                max_in_memory_bytes: 0,
                ..InboxConfig::default()
            },
            dir.path().into(),
        );
        let calls = queue
            .open_batch(&[ToolRequest {
                provider_call_id: "blocking",
                mode: ToolMode::Blocking { reply_bytes: 4 },
                timeout: Duration::from_secs(30),
            }])
            .unwrap();
        let uid = calls[0].uid;
        assert!(matches!(
            queue.submit_completion(uid, ToolOutcome::Succeeded, "done"),
            Ok(Submission::Spill { .. })
        ));
        let deadline = queue.calls[&uid].deadline;
        assert!(queue.take_next(deadline).is_none());
        let error = InboxError::SpillWrite(std::io::ErrorKind::NotFound);
        assert_eq!(
            queue.finish_completion_spill(uid, ToolOutcome::Succeeded, Err(error)),
            Err(error)
        );
        assert_eq!(queue.next_wait(deadline), Some(Duration::ZERO));
        let (messages, charge) = queue.take_next(deadline).unwrap().into_parts();
        assert_eq!(
            messages[0].kind,
            MessageKind::ToolReply {
                call: calls[0].clone(),
                status: ReplyStatus::Completed(ToolOutcome::TimedOut),
            }
        );
        queue.release(charge);
        assert_eq!(queue.usage.messages, 0);
        assert_eq!(queue.usage.bytes, 0);
    }

    #[test]
    fn writing_inputs_keep_priority_until_a_background_result_ages() {
        let age_limit = Duration::from_secs(2);
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::new(
            InboxConfig {
                max_in_memory_bytes: 5,
                promote_background_after: age_limit,
                ..InboxConfig::default()
            },
            dir.path().into(),
        );
        let calls = queue
            .open_batch(&[ToolRequest {
                provider_call_id: "detached",
                mode: ToolMode::Detached {
                    completion_bytes: 0,
                },
                timeout: Duration::from_secs(30),
            }])
            .unwrap();
        let uid = calls[0].uid;
        queue.record_dispatch(uid, true).unwrap();
        assert!(matches!(
            queue
                .submit_completion(uid, ToolOutcome::Succeeded, "")
                .unwrap(),
            Submission::Ready(())
        ));
        let arrived = queue.background[0].1;
        let receipt = queue.take_next(arrived).unwrap();
        queue.release(receipt.charge);
        let Submission::Ready(first) = queue.submit_user("first").unwrap() else {
            panic!("resident input");
        };
        let Submission::Spill {
            token: second,
            directory,
            text,
        } = queue.submit_user("second").unwrap()
        else {
            panic!("second input exceeds memory budget");
        };

        let before_promotion = arrived + age_limit - Duration::from_nanos(1);
        let ready = queue.take_next(before_promotion).unwrap();
        assert_eq!(ready.messages[0].id, first);
        queue.release(ready.charge);
        assert!(queue.take_next(before_promotion).is_none());
        assert_eq!(
            queue.next_wait(before_promotion),
            Some(Duration::from_nanos(1))
        );
        let promoted = queue.take_next(arrived + age_limit).unwrap();
        assert!(matches!(
            promoted.messages[0].kind,
            MessageKind::BackgroundResult { .. }
        ));
        queue.release(promoted.charge);
        let spill = SpillFile::write(&directory, text);
        queue.finish_user_spill(second, spill).unwrap();
        assert_eq!(
            queue.take_next(arrived + age_limit).unwrap().messages[0].id,
            second
        );
    }
}
