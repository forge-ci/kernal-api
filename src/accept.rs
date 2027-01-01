//! Supervised `accept()` for long-running services.
//!
//! A failed `accept()` is usually the host running short of something for a
//! moment: open files, buffers, memory. A service that ends its accept loop on
//! that error stays alive, holds its locks and answers nobody; one that retries
//! at once spins a core. [`AcceptSupervisor`] waits a bounded, growing delay
//! between attempts, writes one line per run of failures, and gives up with
//! [`AcceptLost`] when the listener has stayed broken for too long.
//!
//! The caller must treat [`AcceptLost`] as the loss of the service: exit the
//! process, which releases its locks (see [`AcceptLost::exit_process`]). The
//! same applies to an accept task that ends or panics for any other reason.
//! Raise the open-file limit at startup with
//! [`crate::platform::resources::raise_open_file_limit`].
//!
//! ```no_run
//! # async fn serve(listener: kernal_api::platform::ipc::LocalSocketListener) {
//! let mut supervisor = kernal_api::accept::AcceptSupervisor::new("control socket");
//! loop {
//!     match supervisor.accept(|| listener.accept()).await {
//!         Ok((_stream, _peer)) => { /* launch the connection handler */ }
//!         Err(lost) => lost.exit_process(),
//!     }
//! }
//! # }
//! ```

use std::error::Error;
use std::fmt;
use std::future::Future;
use std::io::{self, Write as _};
use std::time::{Duration, Instant};

/// Exit status of a process that lost a listener.
pub const LISTENER_LOST_EXIT_CODE: i32 = 71;

/// How long to wait between failed attempts, and when to stop trying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcceptPolicy {
    /// Delay after the first failure of a run. Each later one doubles it.
    pub first_delay: Duration,
    /// Largest delay between two attempts.
    pub max_delay: Duration,
    /// A run of failures lasting this long means the listener is lost.
    pub give_up_after: Duration,
}

impl Default for AcceptPolicy {
    /// 10 ms doubling to 1 s, giving up after 60 s.
    fn default() -> Self {
        Self {
            first_delay: Duration::from_millis(10),
            max_delay: Duration::from_secs(1),
            give_up_after: Duration::from_secs(60),
        }
    }
}

/// The listener stayed broken for [`AcceptPolicy::give_up_after`].
#[must_use = "a lost listener must end the service, or the process stays alive and unreachable"]
#[derive(Debug)]
pub struct AcceptLost {
    endpoint: String,
    failing_for: Duration,
    error: io::Error,
}

impl AcceptLost {
    /// The last error `accept()` returned.
    #[must_use]
    pub fn last_error(&self) -> &io::Error {
        &self.error
    }

    /// Report the loss and exit with [`LISTENER_LOST_EXIT_CODE`].
    ///
    /// This deliberately does not drain: a graceful shutdown can wait without
    /// limit on the very resources that ran out.
    pub fn exit_process(self) -> ! {
        // `eprintln!` panics on a closed stderr.
        let _ = writeln!(io::stderr(), "{self}; exiting");
        std::process::exit(LISTENER_LOST_EXIT_CODE)
    }
}

impl fmt::Display for AcceptLost {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}: accept has failed for {:?}: {}",
            self.endpoint, self.failing_for, self.error
        )
    }
}

impl Error for AcceptLost {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

impl From<AcceptLost> for io::Error {
    fn from(lost: AcceptLost) -> Self {
        io::Error::new(lost.error.kind(), lost)
    }
}

#[derive(Debug)]
struct FailureRun {
    since: Instant,
    delay: Duration,
    retry_at: Instant,
}

/// The state of one listener's accept loop.
#[derive(Debug)]
pub struct AcceptSupervisor {
    endpoint: String,
    policy: AcceptPolicy,
    run: Option<FailureRun>,
}

impl AcceptSupervisor {
    /// Supervise the listener called `endpoint` in diagnostics.
    #[must_use]
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self::with_policy(endpoint, AcceptPolicy::default())
    }

    /// As [`Self::new`], with caller-selected delays and give-up time.
    #[must_use]
    pub fn with_policy(endpoint: impl Into<String>, policy: AcceptPolicy) -> Self {
        Self {
            endpoint: endpoint.into(),
            policy,
            run: None,
        }
    }

    /// Accept one connection, retrying failures.
    ///
    /// Canceling this future keeps the run of failures and its pending delay,
    /// so it can be one branch of a race against shutdown.
    ///
    /// # Errors
    /// Returns [`AcceptLost`] once the listener has been failing for
    /// [`AcceptPolicy::give_up_after`].
    pub async fn accept<T, F, Fut>(&mut self, mut accept: F) -> Result<T, AcceptLost>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = io::Result<T>>,
    {
        loop {
            self.ready().await;
            match accept().await {
                Ok(accepted) => {
                    self.succeeded();
                    return Ok(accepted);
                }
                Err(error) => self.failed(error)?,
            }
        }
    }

    /// Wait until the next attempt is due. Immediate unless the last one failed.
    ///
    /// For a listener that [`Self::accept`] cannot borrow (`accept(&mut self)`),
    /// call this, then accept, then [`Self::succeeded`] or [`Self::failed`].
    pub async fn ready(&mut self) {
        if let Some(run) = &self.run {
            let wait = run.retry_at.saturating_duration_since(Instant::now());
            crate::async_engine::sleep(wait).await;
        }
    }

    /// A connection was accepted: the run of failures is over.
    pub fn succeeded(&mut self) {
        self.run = None;
    }

    /// Record a failed attempt; [`Self::ready`] then waits before the next one.
    ///
    /// # Errors
    /// As [`Self::accept`].
    pub fn failed(&mut self, error: io::Error) -> Result<(), AcceptLost> {
        self.failed_at(error, Instant::now())
    }

    fn failed_at(&mut self, error: io::Error, now: Instant) -> Result<(), AcceptLost> {
        // An attempt that stayed pending well past its retry time was not
        // failing meanwhile, so this error starts a new run. Without this, two
        // unrelated errors an idle hour apart would count as one long outage.
        let quiet = self.policy.max_delay.saturating_mul(2);
        if self
            .run
            .as_ref()
            .is_some_and(|run| now.saturating_duration_since(run.retry_at) > quiet)
        {
            self.run = None;
        }
        let Some(run) = &mut self.run else {
            // Once per run: a starved loop must not also flood the log.
            let _ = writeln!(
                io::stderr(),
                "{}: accept failed, retrying: {error}",
                self.endpoint
            );
            let delay = self.policy.first_delay.min(self.policy.max_delay);
            self.run = Some(FailureRun {
                since: now,
                delay,
                retry_at: now + delay,
            });
            return Ok(());
        };
        let failing_for = now.saturating_duration_since(run.since);
        if failing_for >= self.policy.give_up_after {
            return Err(AcceptLost {
                endpoint: self.endpoint.clone(),
                failing_for,
                error,
            });
        }
        run.delay = run.delay.saturating_mul(2).min(self.policy.max_delay);
        run.retry_at = now + run.delay;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEADLINE: Duration = Duration::from_secs(30);

    fn failure() -> io::Error {
        io::Error::other("out of something")
    }

    fn quick() -> AcceptPolicy {
        AcceptPolicy {
            first_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(4),
            give_up_after: Duration::from_millis(30),
        }
    }

    fn runtime() -> crate::async_engine::Runtime {
        crate::async_engine::RuntimeBuilder::current_thread()
            .enable_all()
            .build()
            .expect("runtime")
    }

    fn delay(supervisor: &AcceptSupervisor) -> Duration {
        supervisor.run.as_ref().expect("a run of failures").delay
    }

    #[test]
    fn delays_double_to_the_cap_then_the_listener_is_lost() {
        let mut supervisor = AcceptSupervisor::new("t");
        let policy = AcceptPolicy::default();
        let start = Instant::now();
        let mut now = start;
        let mut delays = Vec::new();
        while now.duration_since(start) < policy.give_up_after {
            supervisor.failed_at(failure(), now).expect("still trying");
            delays.push(delay(&supervisor));
            now += delay(&supervisor);
        }
        assert_eq!(delays[0], policy.first_delay);
        assert_eq!(delays[1], policy.first_delay * 2);
        assert_eq!(delays.last(), Some(&policy.max_delay));
        let lost = supervisor.failed_at(failure(), now).unwrap_err();
        assert_eq!(lost.last_error().to_string(), "out of something");
    }

    #[test]
    fn a_success_or_a_long_quiet_wait_starts_a_new_run() {
        let mut supervisor = AcceptSupervisor::new("t");
        let start = Instant::now();
        let much_later = start + Duration::from_secs(3600);
        supervisor.failed_at(failure(), start).expect("first");
        supervisor
            .failed_at(failure(), much_later)
            .expect("the listener waited quietly in between");
        assert_eq!(delay(&supervisor), AcceptPolicy::default().first_delay);
        supervisor.succeeded();
        assert!(supervisor.run.is_none());
    }

    #[test]
    fn transient_failures_are_retried_until_a_connection_arrives() {
        let mut attempts = 0;
        let accepted = runtime().run_within(
            AcceptSupervisor::with_policy("t", quick()).accept(|| {
                attempts += 1;
                let result = if attempts < 4 {
                    Err(failure())
                } else {
                    Ok(attempts)
                };
                std::future::ready(result)
            }),
            DEADLINE,
        );
        assert_eq!(accepted.expect("in time").expect("recovered"), 4);
    }

    #[test]
    fn a_listener_that_always_fails_is_reported_as_lost() {
        let started = Instant::now();
        let lost = runtime()
            .run_within(
                AcceptSupervisor::with_policy("t", quick())
                    .accept(|| std::future::ready(Err::<(), _>(failure()))),
                DEADLINE,
            )
            .expect("gives up in time")
            .unwrap_err();
        assert!(started.elapsed() >= quick().give_up_after);
        assert!(io::Error::from(lost).to_string().starts_with("t: accept"));
    }
}
