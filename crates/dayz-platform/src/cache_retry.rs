//! Caller-driven cache acquisition retries; no sleeping, file I/O or callbacks.
//!
//! Native FUN_140b1cd30 retries failed opens after Sleep(1000), without a limit.
//! Evidence: ev_3559ed2c3b227549c0c719791a6c0f973e14414029513ef3568109dfb26923d8.
//! Here callers explicitly choose a finite attempt budget and delay. The native
//! delay is provided as a convenience, not a default production policy. Callers
//! perform CacheLease::try_acquire and report completion using elapsed monotonic
//! time. Native progress/update callbacks remain unreconstructed.
use std::{fmt, num::NonZeroU64, time::Duration};

pub const NATIVE_RETRY_DELAY: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: NonZeroU64,
    pub delay_after_failure: Duration,
}

impl RetryPolicy {
    /// Preserve the recovered sleep duration; the caller still chooses the budget.
    pub fn native_delay(max_attempts: NonZeroU64) -> Self {
        Self {
            max_attempts,
            delay_after_failure: NATIVE_RETRY_DELAY,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completion {
    Acquired,
    Exhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Exactly one attempt has been reserved and must be completed before another.
    Attempt {
        number: u64,
    },
    /// Absolute elapsed time in the same clock epoch supplied by the caller.
    WaitUntil(Duration),
    Finished(Completion),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptOutcome {
    Acquired,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryError {
    TimeWentBackwards,
    AttemptInProgress,
    NoAttemptInProgress,
    DeadlineOverflow,
}

impl fmt::Display for RetryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cache retry controller: {self:?}")
    }
}

impl std::error::Error for RetryError {}

#[derive(Debug, Clone, Copy)]
enum State {
    ReadyAt(Duration),
    InProgress,
    Finished(Completion),
}

/// One owner drives attempts and reports their completion using a monotonic clock.
///
/// All failures are eligible for retry, as in the recovered native loop; the
/// controller does not classify OS errors. Exhaustion reports policy completion,
/// not successful acquisition. It stores neither an OS error nor a lease, so the
/// caller must retain the acquisition result. A budget bounds the number of
/// attempts, not their duration or elapsed wall time. A blocked attempt is not
/// cancelled. No new attempt is made automatically.
#[derive(Debug)]
pub struct CacheRetry {
    policy: RetryPolicy,
    state: State,
    started: u64,
    last_time: Duration,
}

impl CacheRetry {
    /// The first attempt is immediately eligible. All timestamps use one epoch.
    pub fn new(policy: RetryPolicy) -> Self {
        Self {
            policy,
            state: State::ReadyAt(Duration::ZERO),
            started: 0,
            last_time: Duration::ZERO,
        }
    }

    pub fn attempts_started(&self) -> u64 {
        self.started
    }

    /// Reserve an attempt if due. Waiting and terminal decisions spend no budget.
    /// Errors leave the state and clock unchanged.
    pub fn try_start(&mut self, now: Duration) -> Result<Decision, RetryError> {
        self.check_time(now)?;
        let decision = match self.state {
            State::InProgress => return Err(RetryError::AttemptInProgress),
            State::Finished(completion) => Decision::Finished(completion),
            State::ReadyAt(at) if now < at => Decision::WaitUntil(at),
            State::ReadyAt(_) => {
                // ReadyAt is only entered while an attempt remains in the budget.
                self.started += 1;
                self.state = State::InProgress;
                Decision::Attempt {
                    number: self.started,
                }
            }
        };
        self.last_time = now;
        Ok(decision)
    }

    /// Schedule the delay from failed-attempt completion, not its start time.
    /// Errors leave the pending attempt and clock unchanged, including overflow.
    pub fn complete(&mut self, now: Duration, outcome: AttemptOutcome) -> Result<(), RetryError> {
        self.check_time(now)?;
        if !matches!(self.state, State::InProgress) {
            return Err(RetryError::NoAttemptInProgress);
        }
        let next = match outcome {
            AttemptOutcome::Acquired => State::Finished(Completion::Acquired),
            AttemptOutcome::Failed if self.started == self.policy.max_attempts.get() => {
                State::Finished(Completion::Exhausted)
            }
            AttemptOutcome::Failed => State::ReadyAt(
                now.checked_add(self.policy.delay_after_failure)
                    .ok_or(RetryError::DeadlineOverflow)?,
            ),
        };
        self.state = next;
        self.last_time = now;
        Ok(())
    }

    fn check_time(&self, now: Duration) -> Result<(), RetryError> {
        if now < self.last_time {
            Err(RetryError::TimeWentBackwards)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn native(attempts: u64) -> CacheRetry {
        CacheRetry::new(RetryPolicy::native_delay(
            NonZeroU64::new(attempts).unwrap(),
        ))
    }

    #[test]
    fn immediate_success_stays_terminal_without_spending_more_budget() {
        let mut retry = native(3);
        assert_eq!(
            retry.try_start(Duration::ZERO),
            Ok(Decision::Attempt { number: 1 })
        );
        retry
            .complete(Duration::ZERO, AttemptOutcome::Acquired)
            .unwrap();
        assert_eq!(
            retry.try_start(Duration::from_secs(100)),
            Ok(Decision::Finished(Completion::Acquired))
        );
        assert_eq!(retry.attempts_started(), 1);
        assert_eq!(
            retry.complete(Duration::from_secs(100), AttemptOutcome::Failed),
            Err(RetryError::NoAttemptInProgress)
        );
    }

    #[test]
    fn native_delay_starts_at_failure_completion_and_allows_exact_boundary() {
        let mut retry = native(2);
        retry.try_start(Duration::from_secs(10)).unwrap();
        retry
            .complete(Duration::from_secs(12), AttemptOutcome::Failed)
            .unwrap();
        let due = Duration::from_secs(13);
        for now in [Duration::from_secs(12), due - Duration::from_nanos(1)] {
            assert_eq!(retry.try_start(now), Ok(Decision::WaitUntil(due)));
            assert_eq!(retry.attempts_started(), 1);
        }
        assert_eq!(retry.try_start(due), Ok(Decision::Attempt { number: 2 }));
        retry.complete(due, AttemptOutcome::Acquired).unwrap();
        assert_eq!(
            retry.try_start(due),
            Ok(Decision::Finished(Completion::Acquired))
        );
    }

    #[test]
    fn budget_includes_first_attempt_and_exhaustion_never_schedules_another() {
        for budget in [1, 3] {
            let mut retry = native(budget);
            for number in 1..=budget {
                let now = Duration::from_secs(number);
                assert_eq!(retry.try_start(now), Ok(Decision::Attempt { number }));
                retry.complete(now, AttemptOutcome::Failed).unwrap();
            }
            assert_eq!(
                retry.try_start(Duration::MAX),
                Ok(Decision::Finished(Completion::Exhausted))
            );
            assert_eq!(retry.attempts_started(), budget);
        }
    }

    #[test]
    fn caller_controls_budget_and_delay_without_an_implicit_cap() {
        let mut retry = CacheRetry::new(RetryPolicy {
            max_attempts: NonZeroU64::new(2).unwrap(),
            delay_after_failure: Duration::ZERO,
        });
        retry.try_start(Duration::ZERO).unwrap();
        retry
            .complete(Duration::ZERO, AttemptOutcome::Failed)
            .unwrap();
        assert_eq!(
            retry.try_start(Duration::ZERO),
            Ok(Decision::Attempt { number: 2 })
        );
        retry
            .complete(Duration::ZERO, AttemptOutcome::Failed)
            .unwrap();
        assert_eq!(
            retry.try_start(Duration::ZERO),
            Ok(Decision::Finished(Completion::Exhausted))
        );
    }

    #[test]
    fn rejects_unpaired_calls_and_backward_time_without_advancing_state() {
        let mut retry = native(2);
        assert_eq!(
            retry.complete(Duration::from_secs(99), AttemptOutcome::Failed),
            Err(RetryError::NoAttemptInProgress)
        );
        retry.try_start(Duration::from_secs(2)).unwrap();
        assert_eq!(
            retry.try_start(Duration::from_secs(99)),
            Err(RetryError::AttemptInProgress)
        );
        assert_eq!(
            retry.complete(Duration::from_secs(1), AttemptOutcome::Failed),
            Err(RetryError::TimeWentBackwards)
        );
        retry
            .complete(Duration::from_secs(3), AttemptOutcome::Failed)
            .unwrap();
        assert_eq!(
            retry.try_start(Duration::from_secs(2)),
            Err(RetryError::TimeWentBackwards)
        );
        assert_eq!(
            retry.try_start(Duration::from_secs(3)),
            Ok(Decision::WaitUntil(Duration::from_secs(4)))
        );
        assert_eq!(
            retry.complete(Duration::from_secs(99), AttemptOutcome::Acquired),
            Err(RetryError::NoAttemptInProgress)
        );
        assert_eq!(
            retry.try_start(Duration::from_secs(4)),
            Ok(Decision::Attempt { number: 2 })
        );
    }

    #[test]
    fn overflowing_deadline_is_reported_without_wrapping_or_spending_an_attempt() {
        let mut retry = native(2);
        retry.try_start(Duration::MAX).unwrap();
        assert_eq!(
            retry.complete(Duration::MAX, AttemptOutcome::Failed),
            Err(RetryError::DeadlineOverflow)
        );
        assert_eq!(retry.attempts_started(), 1);
        assert_eq!(
            retry.try_start(Duration::MAX),
            Err(RetryError::AttemptInProgress)
        );
        // Overflow leaves the controller pending; it cannot silently resume.
        retry
            .complete(Duration::MAX, AttemptOutcome::Acquired)
            .unwrap();
        assert_eq!(
            retry.try_start(Duration::MAX),
            Ok(Decision::Finished(Completion::Acquired))
        );
    }

    #[test]
    fn maximum_caller_budget_finishes_without_counter_or_deadline_overflow() {
        let mut retry = native(u64::MAX);
        retry.started = u64::MAX - 1;
        assert_eq!(
            retry.try_start(Duration::MAX),
            Ok(Decision::Attempt { number: u64::MAX })
        );
        retry
            .complete(Duration::MAX, AttemptOutcome::Failed)
            .unwrap();
        assert_eq!(
            retry.try_start(Duration::MAX),
            Ok(Decision::Finished(Completion::Exhausted))
        );
    }
}
