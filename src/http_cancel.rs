//! Cooperative cancellation for in-flight HTTP requests and streaming bodies.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A shared, one-way cancel switch. Attach it with
/// [`ClientBuilder::cancel_token`](super::ClientBuilder::cancel_token) or
/// [`Client::with_cancel_token`](super::Client::with_cancel_token); clones
/// share one state. After [`cancel`](Self::cancel), pending connects, response
/// heads and body reads of every client holding the token end promptly with
/// [`ErrorKind::Cancelled`](super::ErrorKind::Cancelled), including a
/// [`BlockingResponse`](super::BlockingResponse) read blocked on another
/// thread, and new requests fail before connecting. It never resets.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    state: Arc<State>,
}

#[derive(Debug, Default)]
struct State {
    cancelled: AtomicBool,
    wake: tokio::sync::Notify,
}

impl CancelToken {
    /// A token that has not been cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancel every operation using this token, now and in the future.
    /// Callable from any thread, inside or outside a runtime.
    pub fn cancel(&self) {
        self.state.cancelled.store(true, Ordering::SeqCst);
        self.state.wake.notify_waiters();
    }

    /// Whether [`cancel`](Self::cancel) has been called.
    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::SeqCst)
    }

    /// Resolves once cancelled. Registers before re-checking the flag, so a
    /// concurrent `cancel` cannot be missed.
    pub(super) async fn cancelled(&self) {
        loop {
            let notified = self.state.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}
