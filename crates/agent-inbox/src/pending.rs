use std::time::{Duration, Instant};

use crate::{DeliveryFailure, DeliveryFailureStage, InboxError, queue::Batch};

const AUTOMATIC_RETRIES: u32 = 3;

enum RetryState {
    Ready,
    Waiting {
        failures: u32,
        failed_at: Instant,
        delay: Duration,
    },
    Paused(DeliveryFailure),
}

pub(crate) struct PendingDelivery {
    pub batch: Batch,
    retry: RetryState,
}

impl PendingDelivery {
    pub fn new(batch: Batch) -> Self {
        Self {
            batch,
            retry: RetryState::Ready,
        }
    }

    pub fn record_failure(&mut self, stage: DeliveryFailureStage, base: Duration, now: Instant) {
        self.batch.unload_spills();
        let failures = match self.retry {
            RetryState::Ready => 0,
            RetryState::Waiting { failures, .. } => failures,
            RetryState::Paused(_) => unreachable!("only an attempted delivery can fail"),
        };
        self.retry = if failures == AUTOMATIC_RETRIES {
            RetryState::Paused(DeliveryFailure {
                stage,
                message_ids: self
                    .batch
                    .messages
                    .iter()
                    .map(|message| message.id)
                    .collect(),
            })
        } else {
            RetryState::Waiting {
                failures: failures + 1,
                failed_at: now,
                delay: base.saturating_mul(1 << failures),
            }
        };
    }

    pub fn retry_in(&self, now: Instant) -> Result<Duration, InboxError> {
        match self.retry {
            RetryState::Ready => Ok(Duration::ZERO),
            RetryState::Waiting {
                failed_at, delay, ..
            } => Ok(delay.saturating_sub(now.saturating_duration_since(failed_at))),
            RetryState::Paused(_) => Err(InboxError::DeliveryPaused),
        }
    }

    pub fn failure(&self) -> Option<&DeliveryFailure> {
        match &self.retry {
            RetryState::Paused(failure) => Some(failure),
            _ => None,
        }
    }

    pub fn retry_failed(&mut self) -> bool {
        if self.failure().is_none() {
            return false;
        }
        self.retry = RetryState::Ready;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{InboxConfig, queue::Queue, staging::Submission};

    #[test]
    fn retries_double_the_default_delay_then_pause_until_reset() {
        let config = InboxConfig::default();
        let base = config.history_retry_delay;
        let mut queue = Queue::new(config, std::env::temp_dir().into());
        let Submission::Ready(id) = queue.submit_user("payload").unwrap() else {
            panic!("expected resident input");
        };
        let mut now = Instant::now();
        let mut pending = PendingDelivery::new(queue.take_next(now).unwrap());
        let stage = DeliveryFailureStage::HistoryCommit;
        assert_eq!(pending.retry_in(now), Ok(Duration::ZERO));

        let tick = Duration::from_millis(1);
        for delay in [200, 400, 800].map(Duration::from_millis) {
            pending.record_failure(stage, base, now);
            assert_eq!(pending.retry_in(now), Ok(delay));
            assert_eq!(pending.retry_in(now + delay - tick), Ok(tick));
            assert!(pending.failure().is_none());
            assert!(!pending.retry_failed());
            now += delay;
            assert_eq!(pending.retry_in(now), Ok(Duration::ZERO));
        }

        pending.record_failure(stage, base, now);
        assert_eq!(
            pending.retry_in(now + Duration::from_secs(10)),
            Err(InboxError::DeliveryPaused)
        );
        let failure = pending.failure().unwrap();
        assert_eq!(failure.stage, stage);
        assert_eq!(failure.message_ids.as_ref(), &[id]);

        assert!(pending.retry_failed());
        assert_eq!(pending.retry_in(now), Ok(Duration::ZERO));
        pending.record_failure(stage, base, now);
        assert_eq!(pending.retry_in(now), Ok(base));
    }
}
