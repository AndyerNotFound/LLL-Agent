use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::Instant,
};

use uuid::Uuid;

use crate::{
    HistoryMessage, InboxConfig, InboxError, MessageKind, ReplyStatus, ToolCallId, ToolMode,
    ToolOutcome, ToolRequest, model::validate_identifier,
};

#[derive(Default)]
pub(crate) struct Charge {
    messages: usize,
    bytes: usize,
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
}

impl Batch {
    fn new() -> Self {
        Self {
            messages: Vec::new(),
            charge: Charge::default(),
        }
    }

    fn push(&mut self, message: HistoryMessage, bytes: usize) {
        self.messages.push(message);
        self.charge.messages += 1;
        self.charge.bytes += bytes;
    }
}

struct ReplySlot {
    bytes: usize,
    message: Option<HistoryMessage>,
}

impl ReplySlot {
    fn new(bytes: usize) -> Self {
        Self {
            bytes,
            message: None,
        }
    }
}

// A detached call keeps its result reservation after its provider receipt is consumed.
enum Receipt {
    Pending,
    Ready(HistoryMessage),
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
}

impl Call {
    fn needs_completion(&self) -> bool {
        match &self.replies {
            Replies::Blocking(slot)
            | Replies::Detached {
                result: Some(slot), ..
            } => slot.message.is_none(),
            Replies::Detached { result: None, .. } => false,
        }
    }

    fn provider_reply_ready(&self) -> bool {
        match &self.replies {
            Replies::Blocking(slot) => slot.message.is_some(),
            Replies::Detached { receipt, .. } => matches!(receipt, Receipt::Ready(_)),
        }
    }
}

pub(crate) struct Queue {
    config: InboxConfig,
    usage: Charge,
    users: VecDeque<HistoryMessage>,
    ordered_calls: Vec<Uuid>,
    calls: HashMap<Uuid, Call>,
    background: VecDeque<(Uuid, Instant)>,
}

impl Queue {
    pub fn new(config: InboxConfig) -> Self {
        Self {
            config,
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

    fn reserve(&mut self, charge: Charge) -> Result<(), InboxError> {
        if charge.messages > self.config.max_messages - self.usage.messages
            || charge.bytes > self.config.max_payload_bytes - self.usage.bytes
        {
            return Err(InboxError::Full);
        }
        self.usage.messages += charge.messages;
        self.usage.bytes += charge.bytes;
        Ok(())
    }

    pub fn release(&mut self, charge: Charge) {
        self.usage.messages -= charge.messages;
        self.usage.bytes -= charge.bytes;
    }

    pub fn push_user(&mut self, payload: &str) -> Result<Uuid, InboxError> {
        self.reserve(Charge {
            messages: 1,
            bytes: payload.len(),
        })?;
        let message = HistoryMessage::new(MessageKind::UserInput, payload);
        let id = message.id;
        self.users.push_back(message);
        Ok(id)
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
                ToolMode::Blocking { reply_bytes } => charge.add_slot(reply_bytes)?,
                ToolMode::Detached { completion_bytes } => {
                    charge.add_slot(0)?;
                    charge.add_slot(completion_bytes)?;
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
                        Replies::Blocking(ReplySlot::new(reply_bytes))
                    }
                    ToolMode::Detached { completion_bytes } => Replies::Detached {
                        receipt: Receipt::Pending,
                        result: Some(ReplySlot::new(completion_bytes)),
                    },
                };
                self.ordered_calls.push(id.uid);
                self.calls.insert(
                    id.uid,
                    Call {
                        id: id.clone(),
                        deadline,
                        replies,
                    },
                );
                id
            })
            .collect())
    }

    pub fn record_dispatch(&mut self, uid: Uuid, accepted: bool) -> Result<(), InboxError> {
        let call = self.calls.get_mut(&uid).ok_or(InboxError::InactiveCall)?;
        let Replies::Detached { receipt, result } = &mut call.replies else {
            return Err(InboxError::UnexpectedDispatchReceipt);
        };
        if !matches!(receipt, Receipt::Pending) {
            return Err(InboxError::DuplicateReply);
        }
        // Completion proves the launch happened even if its receipt never arrived.
        let dispatched = accepted || result.as_ref().is_some_and(|slot| slot.message.is_some());
        let status = if dispatched {
            ReplyStatus::Dispatched
        } else {
            ReplyStatus::DispatchFailed
        };
        *receipt = Receipt::Ready(HistoryMessage::new(
            MessageKind::ToolReply {
                call: call.id.clone(),
                status,
            },
            "",
        ));
        if !dispatched && let Some(slot) = result.take() {
            self.release(Charge {
                messages: 1,
                bytes: slot.bytes,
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
                matches!(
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

    pub fn record_completion(
        &mut self,
        uid: Uuid,
        outcome: ToolOutcome,
        payload: &str,
    ) -> Result<(), InboxError> {
        let call = self.calls.get_mut(&uid).ok_or(InboxError::InactiveCall)?;
        let now = Instant::now();
        if now >= call.deadline {
            return Err(InboxError::InactiveCall);
        }
        if complete(call, outcome, payload)? {
            self.background.push_back((uid, now));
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
            let call = self.calls.get_mut(&uid).expect("expired pending call");
            if complete(call, ToolOutcome::TimedOut, "").expect("reserved timeout reply") {
                self.background.push_back((uid, now));
            }
        }
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.calls
            .values()
            .filter(|call| call.needs_completion())
            .map(|call| call.deadline)
            .min()
    }

    pub fn take_next(&mut self, now: Instant) -> Option<Batch> {
        self.expire(now);
        if self.has_provider_batch() {
            return self.take_provider_batch();
        }
        let take_background = self.background.front().is_some_and(|&(_, arrived)| {
            self.users.is_empty()
                || now.saturating_duration_since(arrived) >= self.config.promote_background_after
        });
        let mut batch = Batch::new();
        if take_background {
            let (uid, _) = self.background.pop_front().expect("ready background event");
            let call = self.calls.remove(&uid).expect("registered background call");
            let Replies::Detached {
                result: Some(slot),
                receipt: Receipt::Taken,
            } = call.replies
            else {
                unreachable!("background event was selected before its provider receipt");
            };
            batch.push(
                slot.message.expect("completed background result"),
                slot.bytes,
            );
        } else {
            let message = self.users.pop_front()?;
            let bytes = message.payload.len();
            batch.push(message, bytes);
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
                Replies::Blocking(slot) => {
                    batch.push(slot.message.take().expect("complete reply"), slot.bytes)
                }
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

fn complete(call: &mut Call, outcome: ToolOutcome, payload: &str) -> Result<bool, InboxError> {
    let (slot, background) = match &mut call.replies {
        Replies::Blocking(slot) => (slot, false),
        Replies::Detached {
            result: Some(slot), ..
        } => (slot, true),
        Replies::Detached { result: None, .. } => return Err(InboxError::InactiveCall),
    };
    if slot.message.is_some() {
        return Err(InboxError::DuplicateReply);
    }
    if payload.len() > slot.bytes {
        return Err(InboxError::PayloadTooLarge);
    }
    let id = call.id.clone();
    let kind = if background {
        MessageKind::BackgroundResult { call: id, outcome }
    } else {
        MessageKind::ToolReply {
            call: id,
            status: ReplyStatus::Completed(outcome),
        }
    };
    slot.message = Some(HistoryMessage::new(kind, payload));
    Ok(background)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn users_stay_fifo_while_waiting_background_results_gain_priority() {
        let age_limit = Duration::from_secs(2);
        let mut queue = Queue::new(InboxConfig {
            promote_background_after: age_limit,
            ..InboxConfig::default()
        });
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
        queue
            .record_completion(uid, ToolOutcome::Succeeded, "")
            .unwrap();
        let arrived = queue.background[0].1;
        let receipt = queue.take_next(arrived).unwrap();
        queue.release(receipt.charge);
        let first = queue.push_user("first").unwrap();
        let second = queue.push_user("second").unwrap();

        let before_promotion = queue
            .take_next(arrived + age_limit - Duration::from_nanos(1))
            .unwrap();
        assert_eq!(before_promotion.messages[0].id, first);
        queue.release(before_promotion.charge);
        let promoted = queue.take_next(arrived + age_limit).unwrap();
        assert!(matches!(
            promoted.messages[0].kind,
            MessageKind::BackgroundResult { .. }
        ));
        queue.release(promoted.charge);
        assert_eq!(
            queue.take_next(arrived + age_limit).unwrap().messages[0].id,
            second
        );
    }
}
