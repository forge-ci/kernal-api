//! Facade-owned asynchronous reader/writer locking.
//!
//! The lock is fair and write-preferring: once a writer queues, later readers
//! wait behind it, so a steady stream of readers cannot starve an exclusive
//! section. Every guard is a facade-owned newtype; no backend guard type
//! crosses the facade.

use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::LockHolder;

/// An asynchronous reader/writer lock with FIFO writer preference.
///
/// Borrowed guards ([`Self::read`], [`Self::write`]) tie the lease to a
/// borrow of the lock. Owned guards ([`Self::read_owned`],
/// [`Self::write_owned`]) take an `Arc<RwLock<T>>` and may be moved into
/// launched work or stored alongside the value they protect.
pub struct RwLock<T> {
    inner: Arc<tokio::sync::RwLock<T>>,
    holders: Arc<HolderSet>,
}

/// Every current holder of one lock: one writer, or any number of readers.
/// Its critical sections only push or remove a small value, so they cannot
/// themselves wait.
#[derive(Default)]
struct HolderSet {
    next: AtomicU64,
    held: std::sync::Mutex<Vec<(u64, LockHolder)>>,
}

impl HolderSet {
    fn register(self: &Arc<Self>, location: &'static Location<'static>) -> Holding {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.lock()
            .push((id, LockHolder::starting_now(location)));
        Holding {
            set: Arc::clone(self),
            id,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(u64, LockHolder)>> {
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One guard's entry in its lock's [`HolderSet`]. Each guard declares it
/// before the backend guard, so the entry is removed while the lock is still
/// held and never outlives the lease.
struct Holding {
    set: Arc<HolderSet>,
    id: u64,
}

impl Drop for Holding {
    fn drop(&mut self) {
        self.set.lock().retain(|(id, _)| *id != self.id);
    }
}

impl<T> RwLock<T> {
    /// Create an unlocked value.
    pub fn new(value: T) -> Self {
        Self {
            inner: Arc::new(tokio::sync::RwLock::new(value)),
            holders: Arc::default(),
        }
    }

    /// Every current holder, oldest first: where each guard was acquired and
    /// for how long. Use it to report a stuck holder after a bounded
    /// acquisition such as [`Self::write_within`] expires.
    pub fn holders(&self) -> Vec<LockHolder> {
        self.holders
            .lock()
            .iter()
            .map(|(_, holder)| *holder)
            .collect()
    }

    /// Acquire a borrowed shared guard, queuing behind earlier writers.
    ///
    /// Cancelling the pending acquisition removes its waiter.
    #[deprecated(note = "waits forever for a stuck holder; use `read_within` (#433)")]
    #[track_caller]
    pub fn read(&self) -> impl Future<Output = RwLockReadGuard<'_, T>> + '_ {
        let at = Location::caller();
        async move {
            let inner = self.inner.read().await;
            RwLockReadGuard {
                _holding: self.holders.register(at),
                inner,
            }
        }
    }

    /// Acquire a borrowed exclusive guard. Readers arriving after this writer
    /// queues wait behind it. Cancelling the pending acquisition loses its
    /// queue position.
    #[deprecated(note = "waits forever for a stuck holder; use `write_within` (#433)")]
    #[track_caller]
    pub fn write(&self) -> impl Future<Output = RwLockWriteGuard<'_, T>> + '_ {
        let at = Location::caller();
        async move {
            let inner = self.inner.write().await;
            RwLockWriteGuard {
                _holding: self.holders.register(at),
                inner,
            }
        }
    }

    /// Acquire a shared borrowed guard, waiting at most `timeout`. An expired
    /// wait leaves the queue without acquiring the lock.
    ///
    /// # Errors
    ///
    /// Returns [`super::LockTimedOut`] if the lock was not acquired in time.
    /// Requires a runtime with its timer enabled.
    #[track_caller]
    pub fn read_within(
        &self,
        timeout: Duration,
    ) -> impl Future<Output = Result<RwLockReadGuard<'_, T>, super::LockTimedOut>> + '_ {
        let at = Location::caller();
        async move {
            let inner = super::timeout(timeout, self.inner.read())
                .await
                .map_err(|_| super::LockTimedOut)?;
            Ok(RwLockReadGuard {
                _holding: self.holders.register(at),
                inner,
            })
        }
    }

    /// Acquire an exclusive borrowed guard, waiting at most `timeout`.
    ///
    /// # Errors
    ///
    /// As [`Self::read_within`].
    #[track_caller]
    pub fn write_within(
        &self,
        timeout: Duration,
    ) -> impl Future<Output = Result<RwLockWriteGuard<'_, T>, super::LockTimedOut>> + '_ {
        let at = Location::caller();
        async move {
            let inner = super::timeout(timeout, self.inner.write())
                .await
                .map_err(|_| super::LockTimedOut)?;
            Ok(RwLockWriteGuard {
                _holding: self.holders.register(at),
                inner,
            })
        }
    }

    /// Acquire an owned shared guard that keeps the lock alive.
    ///
    /// Cancelling the pending acquisition removes its waiter.
    #[deprecated(note = "waits forever for a stuck holder; use `read_owned_within` (#433)")]
    #[track_caller]
    pub fn read_owned(self: Arc<Self>) -> impl Future<Output = OwnedRwLockReadGuard<T>> {
        let at = Location::caller();
        async move {
            let inner = Arc::clone(&self.inner).read_owned().await;
            OwnedRwLockReadGuard {
                _holding: self.holders.register(at),
                inner,
            }
        }
    }

    /// Acquire an owned exclusive guard that keeps the lock alive. Readers
    /// arriving after this writer queues wait behind it.
    #[deprecated(note = "waits forever for a stuck holder; use `write_owned_within` (#433)")]
    #[track_caller]
    pub fn write_owned(self: Arc<Self>) -> impl Future<Output = OwnedRwLockWriteGuard<T>> {
        let at = Location::caller();
        async move {
            let inner = Arc::clone(&self.inner).write_owned().await;
            OwnedRwLockWriteGuard {
                _holding: self.holders.register(at),
                inner,
            }
        }
    }

    /// Acquire an owned shared guard, waiting at most `timeout`.
    ///
    /// # Errors
    ///
    /// As [`Self::read_within`].
    /// Run `access` on a shared view of the value, waiting at most `timeout`
    /// for read access. As [`super::Mutex::with_within`], the closure is
    /// synchronous and the guard never escapes.
    ///
    /// # Errors
    ///
    /// As [`Self::read_within`].
    #[track_caller]
    pub fn read_with_within<'a, R>(
        &'a self,
        timeout: Duration,
        access: impl FnOnce(&T) -> R + 'a,
    ) -> impl Future<Output = Result<R, super::LockTimedOut>> + 'a {
        let acquire = self.read_within(timeout);
        async move { Ok(access(&*acquire.await?)) }
    }

    /// Run `access` on an exclusive view of the value, waiting at most
    /// `timeout` for write access. As [`Self::read_with_within`].
    ///
    /// # Errors
    ///
    /// As [`Self::write_within`].
    #[track_caller]
    pub fn write_with_within<'a, R>(
        &'a self,
        timeout: Duration,
        access: impl FnOnce(&mut T) -> R + 'a,
    ) -> impl Future<Output = Result<R, super::LockTimedOut>> + 'a {
        let acquire = self.write_within(timeout);
        async move { Ok(access(&mut *acquire.await?)) }
    }

    #[track_caller]
    pub fn read_owned_within(
        self: Arc<Self>,
        timeout: Duration,
    ) -> impl Future<Output = Result<OwnedRwLockReadGuard<T>, super::LockTimedOut>> {
        let at = Location::caller();
        async move {
            let inner = super::timeout(timeout, Arc::clone(&self.inner).read_owned())
                .await
                .map_err(|_| super::LockTimedOut)?;
            Ok(OwnedRwLockReadGuard {
                _holding: self.holders.register(at),
                inner,
            })
        }
    }

    /// Acquire an owned exclusive guard, waiting at most `timeout`.
    ///
    /// # Errors
    ///
    /// As [`Self::read_within`].
    #[track_caller]
    pub fn write_owned_within(
        self: Arc<Self>,
        timeout: Duration,
    ) -> impl Future<Output = Result<OwnedRwLockWriteGuard<T>, super::LockTimedOut>> {
        let at = Location::caller();
        async move {
            let inner = super::timeout(timeout, Arc::clone(&self.inner).write_owned())
                .await
                .map_err(|_| super::LockTimedOut)?;
            Ok(OwnedRwLockWriteGuard {
                _holding: self.holders.register(at),
                inner,
            })
        }
    }

    /// Block this thread until a shared guard is available.
    ///
    /// # Panics
    ///
    /// Panics when called from inside an asynchronous execution context. Use
    /// it only from a synchronous thread or the runtime's blocking-work lane
    /// ([`super::launch_blocking`]).
    #[deprecated(note = "waits forever for a stuck holder; use `blocking_read_within` (#433)")]
    #[track_caller]
    pub fn blocking_read(&self) -> RwLockReadGuard<'_, T> {
        let inner = self.inner.blocking_read();
        RwLockReadGuard {
            _holding: self.holders.register(Location::caller()),
            inner,
        }
    }

    /// Block this thread until a shared guard is available or
    /// `timeout` elapses.
    ///
    /// # Errors
    ///
    /// Returns [`super::LockTimedOut`] if the guard is not available within
    /// `timeout`; no guard or queue position is kept.
    ///
    /// # Panics
    ///
    /// Panics when called from inside an asynchronous execution context, like
    /// the unbounded form.
    #[track_caller]
    pub fn blocking_read_within(
        &self,
        timeout: Duration,
    ) -> Result<RwLockReadGuard<'_, T>, super::LockTimedOut> {
        assert!(
            super::RuntimeHandle::current().is_err(),
            "a bounded blocking lock must not park an asynchronous execution context"
        );
        let inner = super::park_within(self.inner.read(), timeout).ok_or(super::LockTimedOut)?;
        Ok(RwLockReadGuard {
            _holding: self.holders.register(Location::caller()),
            inner,
        })
    }

    /// Block this thread until an exclusive guard is available.
    ///
    /// # Panics
    ///
    /// Panics when called from inside an asynchronous execution context. Use
    /// it only from a synchronous thread or the runtime's blocking-work lane
    /// ([`super::launch_blocking`]).
    #[deprecated(note = "waits forever for a stuck holder; use `blocking_write_within` (#433)")]
    #[track_caller]
    pub fn blocking_write(&self) -> RwLockWriteGuard<'_, T> {
        let inner = self.inner.blocking_write();
        RwLockWriteGuard {
            _holding: self.holders.register(Location::caller()),
            inner,
        }
    }

    /// Block this thread until an exclusive guard is available or
    /// `timeout` elapses.
    ///
    /// # Errors
    ///
    /// Returns [`super::LockTimedOut`] if the guard is not available within
    /// `timeout`; no guard or queue position is kept.
    ///
    /// # Panics
    ///
    /// Panics when called from inside an asynchronous execution context, like
    /// the unbounded form.
    #[track_caller]
    pub fn blocking_write_within(
        &self,
        timeout: Duration,
    ) -> Result<RwLockWriteGuard<'_, T>, super::LockTimedOut> {
        assert!(
            super::RuntimeHandle::current().is_err(),
            "a bounded blocking lock must not park an asynchronous execution context"
        );
        let inner = super::park_within(self.inner.write(), timeout).ok_or(super::LockTimedOut)?;
        Ok(RwLockWriteGuard {
            _holding: self.holders.register(Location::caller()),
            inner,
        })
    }

    /// Attempt an owned shared guard without waiting.
    ///
    /// This never bypasses an already queued writer: while a writer holds or
    /// waits for the lock the attempt fails.
    ///
    /// # Errors
    ///
    /// Returns [`RwLockTryLockError`] when the guard is not immediately
    /// available.
    #[track_caller]
    pub fn try_read_owned(self: Arc<Self>) -> Result<OwnedRwLockReadGuard<T>, RwLockTryLockError> {
        let inner = Arc::clone(&self.inner)
            .try_read_owned()
            .map_err(|_| RwLockTryLockError)?;
        Ok(OwnedRwLockReadGuard {
            _holding: self.holders.register(Location::caller()),
            inner,
        })
    }

    /// Consume the lock and return the protected value.
    ///
    /// Returns `None` when an owned guard is still alive, because that guard
    /// keeps the value reachable.
    pub fn into_inner(self) -> Option<T> {
        Arc::into_inner(self.inner).map(tokio::sync::RwLock::into_inner)
    }
}

impl<T: Default> Default for RwLock<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> std::fmt::Debug for RwLock<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RwLock").finish_non_exhaustive()
    }
}

/// Shared lease returned by [`RwLock::read`] and [`RwLock::blocking_read`].
pub struct RwLockReadGuard<'a, T> {
    _holding: Holding,
    inner: tokio::sync::RwLockReadGuard<'a, T>,
}

impl<T> Deref for RwLockReadGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner
    }
}

/// Exclusive lease returned by [`RwLock::write`] and [`RwLock::blocking_write`].
pub struct RwLockWriteGuard<'a, T> {
    _holding: Holding,
    inner: tokio::sync::RwLockWriteGuard<'a, T>,
}

impl<T> Deref for RwLockWriteGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> DerefMut for RwLockWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}

/// Owned shared lease returned by [`RwLock::read_owned`].
pub struct OwnedRwLockReadGuard<T> {
    _holding: Holding,
    inner: tokio::sync::OwnedRwLockReadGuard<T>,
}

impl<T> Deref for OwnedRwLockReadGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner
    }
}

/// Owned exclusive lease returned by [`RwLock::write_owned`].
pub struct OwnedRwLockWriteGuard<T> {
    _holding: Holding,
    inner: tokio::sync::OwnedRwLockWriteGuard<T>,
}

impl<T> Deref for OwnedRwLockWriteGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> DerefMut for OwnedRwLockWriteGuard<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}

macro_rules! debug_guard {
    ($($guard:ident$(<$lifetime:lifetime>)?),+) => {$(
        impl<T: std::fmt::Debug> std::fmt::Debug for $guard<$($lifetime,)? T> {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Debug::fmt(&**self, formatter)
            }
        }
    )+};
}

debug_guard!(
    RwLockReadGuard<'_>,
    RwLockWriteGuard<'_>,
    OwnedRwLockReadGuard,
    OwnedRwLockWriteGuard
);

/// A non-waiting lock attempt found the lock busy.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("rwlock is busy")]
pub struct RwLockTryLockError;
