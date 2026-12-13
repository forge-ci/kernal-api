//! Monotonic one-shot completion latch replacing cyclic rendezvous barriers
//! (`forge-ci/kernal-api#753`, `forge-ci/soldr#4766`).
//!
//! Unlike `std::sync::Barrier` / `tokio::sync::Barrier`, a [`CompletionLatch`]
//! moves strictly in one direction (`remaining` decrements toward `0` and stays
//! at `0`). It has no generation counter that resets on completion, so a timed-out
//! caller or straggler worker can never wedge the next generation.
//!
//! Workers should acquire a [`CompletionGuard`] via [`CompletionLatch::guard`]
//! so panics and early returns always call [`CompletionLatch::complete`] and
//! never leave waiters stranded.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use super::DeadlineElapsed;

/// Monotonic one-shot completion latch usable from both async and blocking code.
#[derive(Debug)]
pub struct CompletionLatch {
    remaining: AtomicUsize,
    async_notify: Notify,
    blocking_gate: Mutex<()>,
    blocking_ready: Condvar,
}

/// RAII guard that calls [`CompletionLatch::complete`] on drop, including on
/// panic unwind.
#[derive(Debug)]
pub struct CompletionGuard<'a> {
    latch: &'a CompletionLatch,
    completed: bool,
}

impl CompletionLatch {
    /// Create a latch that opens once `parties` completions have been recorded.
    /// A latch with `parties == 0` starts already complete.
    pub fn new(parties: usize) -> Self {
        Self {
            remaining: AtomicUsize::new(parties),
            async_notify: Notify::new(),
            blocking_gate: Mutex::new(()),
            blocking_ready: Condvar::new(),
        }
    }

    /// Number of parties still outstanding.
    pub fn remaining(&self) -> usize {
        self.remaining.load(Ordering::Acquire)
    }

    /// Whether all parties have completed.
    pub fn is_complete(&self) -> bool {
        self.remaining() == 0
    }

    /// Create an RAII guard that records one completion when dropped.
    pub fn guard(&self) -> CompletionGuard<'_> {
        CompletionGuard {
            latch: self,
            completed: false,
        }
    }

    /// Record one party completion. Monotonic: extra calls once complete are
    /// safe no-ops.
    pub fn complete(&self) {
        let mut current = self.remaining.load(Ordering::Acquire);
        loop {
            if current == 0 {
                return;
            }
            match self.remaining.compare_exchange_weak(
                current,
                current - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(1) => {
                    // Hold the blocking gate briefly before notifying so no
                    // blocking waiter can miss the transition between checking
                    // `remaining` and entering `wait_timeout`.
                    let _gate = self
                        .blocking_gate
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    self.blocking_ready.notify_all();
                    drop(_gate);
                    self.async_notify.notify_waiters();
                    return;
                }
                Ok(_) => return,
                Err(observed) => current = observed,
            }
        }
    }

    /// Wait asynchronously until all parties complete or `timeout` elapses.
    #[must_use = "CompletionLatch::wait_within timeout must be handled explicitly"]
    pub async fn wait_within(&self, timeout: Duration) -> Result<(), DeadlineElapsed> {
        if self.is_complete() {
            return Ok(());
        }
        let notified = self.async_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_complete() {
            return Ok(());
        }
        tokio::time::timeout(timeout, notified)
            .await
            .map_err(|_| DeadlineElapsed)
    }

    /// Wait on a blocking OS thread until all parties complete or `timeout` elapses.
    #[must_use = "CompletionLatch::wait_blocking_within timeout must be handled explicitly"]
    pub fn wait_blocking_within(&self, timeout: Duration) -> Result<(), DeadlineElapsed> {
        if self.is_complete() {
            return Ok(());
        }
        let deadline = Instant::now() + timeout;
        let mut gate = self
            .blocking_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if self.is_complete() {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(DeadlineElapsed);
            }
            let (next_gate, wait_res) = self
                .blocking_ready
                .wait_timeout(gate, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            gate = next_gate;
            if self.is_complete() {
                return Ok(());
            }
            if wait_res.timed_out() {
                return Err(DeadlineElapsed);
            }
        }
    }
}

impl CompletionGuard<'_> {
    /// Complete early and consume the guard.
    pub fn complete(mut self) {
        self.completed = true;
        self.latch.complete();
    }
}

impl Drop for CompletionGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.latch.complete();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn blocking_wait_completes_and_extra_complete_is_idempotent() {
        let latch = Arc::new(CompletionLatch::new(2));
        let worker_latch = Arc::clone(&latch);
        let handle = std::thread::spawn(move || {
            let _guard = worker_latch.guard();
        });
        latch.complete();
        latch
            .wait_blocking_within(Duration::from_secs(2))
            .expect("latch must open once both parties complete");
        latch.complete();
        assert!(latch.is_complete());
        handle.join().unwrap();
    }

    #[test]
    fn blocking_wait_times_out_when_straggler_remains_and_opens_later() {
        let latch = CompletionLatch::new(2);
        latch.complete();
        assert!(latch
            .wait_blocking_within(Duration::from_millis(30))
            .is_err());
        assert_eq!(latch.remaining(), 1);
        latch.complete();
        assert!(latch
            .wait_blocking_within(Duration::from_millis(50))
            .is_ok());
    }

    #[test]
    fn guard_completes_on_panic_unwind() {
        let latch = Arc::new(CompletionLatch::new(1));
        let worker_latch = Arc::clone(&latch);
        let handle = std::thread::spawn(move || {
            let _guard = worker_latch.guard();
            panic!("synthetic worker panic");
        });
        assert!(handle.join().is_err());
        assert!(
            latch
                .wait_blocking_within(Duration::from_millis(100))
                .is_ok(),
            "panicking worker with CompletionGuard must still open the latch"
        );
    }

    #[tokio::test]
    async fn async_wait_within_opens_and_times_out_cleanly() {
        let latch = Arc::new(CompletionLatch::new(1));
        assert!(latch.wait_within(Duration::from_millis(20)).await.is_err());
        let trigger = Arc::clone(&latch);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            trigger.complete();
        });
        latch
            .wait_within(Duration::from_secs(2))
            .await
            .expect("async waiter must wake when latch opens");
    }
}
