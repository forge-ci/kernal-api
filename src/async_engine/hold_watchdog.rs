//! A scheduled hold-budget watchdog for [`Mutex`] and [`RwLock`] (#433).
//!
//! The default response to an over-budget hold is a report carrying a typed
//! [`HoldBudgetExceeded`]; nothing is aborted or released. An application
//! that wants a stuck holder to end the process opts in by aborting from its
//! report callback.

use std::sync::{Arc, Weak};
use std::time::Duration;

use super::{LockHolder, Mutex, PeriodicTimer, RwLock, Task};

/// A lock was held longer than its watchdog's budget. Reported once per
/// hold, while the hold is still in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "kernal-api lock acquired at {location} held for {held_for:?}, over its {budget:?} budget",
    location = holder.location(),
    held_for = holder.held_for()
)]
pub struct HoldBudgetExceeded {
    holder: LockHolder,
    budget: Duration,
}

impl HoldBudgetExceeded {
    /// The over-budget holder: where it acquired the lock and since when.
    pub fn holder(&self) -> LockHolder {
        self.holder
    }

    /// The budget the hold exceeded.
    pub fn budget(&self) -> Duration {
        self.budget
    }
}

/// A lock whose current holders the watchdog can list.
trait Held: Send + Sync + 'static {
    fn current_holders(&self) -> Vec<LockHolder>;
}

impl<T: Send + 'static> Held for Mutex<T> {
    fn current_holders(&self) -> Vec<LockHolder> {
        self.holder().into_iter().collect()
    }
}

impl<T: Send + Sync + 'static> Held for RwLock<T> {
    fn current_holders(&self) -> Vec<LockHolder> {
        self.holders()
    }
}

fn watch<L: Held>(
    lock: &Arc<L>,
    budget: Duration,
    period: Duration,
    mut report: impl FnMut(HoldBudgetExceeded) + Send + 'static,
) -> std::io::Result<Task<()>> {
    let mut timer = PeriodicTimer::new(period)?;
    let lock: Weak<L> = Arc::downgrade(lock);
    Ok(super::launch(async move {
        let mut reported: Vec<LockHolder> = Vec::new();
        loop {
            timer.tick().await;
            let Some(lock) = lock.upgrade() else { return };
            let holders = lock.current_holders();
            drop(lock);
            reported.retain(|holder| holders.contains(holder));
            for holder in holders {
                if holder.held_for() > budget && !reported.contains(&holder) {
                    reported.push(holder);
                    report(HoldBudgetExceeded { holder, budget });
                }
            }
        }
    }))
}

impl<T: Send + 'static> Mutex<T> {
    /// Check every `period` that no hold of this lock lasts longer than
    /// `budget`, calling `report` once for each hold that does. The task ends
    /// when the last `Arc` to the lock is dropped; dropping the returned
    /// [`Task`] cancels it, so detach it to watch for the lock's lifetime.
    ///
    /// # Errors
    ///
    /// As [`PeriodicTimer::new`]: outside a runtime, or for a zero or
    /// out-of-range `period`.
    pub fn watch_holds(
        self: &Arc<Self>,
        budget: Duration,
        period: Duration,
        report: impl FnMut(HoldBudgetExceeded) + Send + 'static,
    ) -> std::io::Result<Task<()>> {
        watch(self, budget, period, report)
    }
}

impl<T: Send + Sync + 'static> RwLock<T> {
    /// As [`Mutex::watch_holds`], for every reader and the writer.
    ///
    /// # Errors
    ///
    /// As [`Mutex::watch_holds`].
    pub fn watch_holds(
        self: &Arc<Self>,
        budget: Duration,
        period: Duration,
        report: impl FnMut(HoldBudgetExceeded) + Send + 'static,
    ) -> std::io::Result<Task<()>> {
        watch(self, budget, period, report)
    }
}
