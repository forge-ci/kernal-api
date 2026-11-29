//! Synchronous process-signal handling without an async runtime.
//!
//! This is the runtime-free counterpart of
//! [`async_engine::wait_for_interrupt`](crate::async_engine::wait_for_interrupt)
//! and the daemon-oriented `control_signal` module. It is what a command-line
//! tool needs before (or without) any Tokio runtime: Ctrl+C tracking,
//! terminal-resize notifications, per-kind Windows console events, and
//! signal forwarding to children. See `docs/process-signals.md`.
//!
//! # Three layers
//!
//! - [`on_signal`] runs a callback on a dedicated thread for every delivery
//!   and returns a [`SignalHandlerGuard`] that unregisters it on drop.
//! - [`on_signal_chained`] does the same, but the callback returns a
//!   [`Disposition`]; [`Disposition::NotHandled`] passes the delivery to the
//!   next handler in the chain.
//! - [`register_raw`], [`register_flag`] and [`register_counter`] are the low
//!   level: on Unix the action runs inside the signal handler itself, so it
//!   must be async-signal-safe. [`unregister_raw`] removes one.
//!
//! # Chain order
//!
//! Chained handlers ([`on_signal`] and [`on_signal_chained`]) for one signal
//! run newest first, like Windows `SetConsoleCtrlHandler`. The first one that
//! returns [`Disposition::Handled`] ends the chain; [`on_signal`] handlers
//! always count as handled. Raw actions are not part of the chain: every raw
//! action registered for the signal runs, oldest first, before the chain.
//!
//! When no chained handler handles a delivery, Windows falls through to
//! console handlers registered before this module's first registration and
//! then to the system default (which ends the process for Ctrl+C). On Unix
//! the delivery is consumed: once any handler or raw action has been
//! registered for a signal, that signal no longer takes its default action
//! for the rest of the process lifetime, even after every guard is dropped.
//!
//! # Threads
//!
//! On Unix one dispatcher thread, started on first registration, runs every
//! chained handler, so a slow handler delays later deliveries. On Windows the
//! system runs console handlers on a thread it creates for each event. Either
//! way a handler never runs in signal context and may lock, allocate and do
//! I/O. A handler may drop its own guard; any other guard dropped while its
//! handler is running waits for that call to finish.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// A process signal or console event this module can observe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ProcessSignal {
    /// `SIGINT` on Unix; `CTRL_C_EVENT` on Windows.
    Interrupt,
    /// `SIGTERM` on Unix. Not available on Windows.
    Terminate,
    /// `SIGHUP` on Unix. Not available on Windows.
    Hangup,
    /// `SIGQUIT` on Unix. Not available on Windows.
    Quit,
    /// `SIGWINCH` (terminal resized) on Unix. Not available on Windows.
    WindowChange,
    /// `SIGTSTP` (terminal stop, Ctrl+Z) on Unix. Not available on Windows.
    ///
    /// Registering it replaces the default stop: the process no longer
    /// stops on Ctrl+Z. A handler that still wants to stop must do so
    /// itself, for example by resetting `SIGTSTP` to `SIG_DFL` and
    /// re-raising it, or by sending itself `SIGSTOP`.
    TerminalStop,
    /// `SIGTTIN` (background read from the terminal) on Unix. Not available
    /// on Windows. Registering it replaces the default stop, as for
    /// [`TerminalStop`](Self::TerminalStop).
    TerminalInput,
    /// `SIGTTOU` (background write to the terminal) on Unix. Not available
    /// on Windows. Registering it replaces the default stop, as for
    /// [`TerminalStop`](Self::TerminalStop).
    TerminalOutput,
    /// `SIGCONT` (continued after a stop) on Unix. Not available on Windows.
    /// The kernel resumes the process whether or not a handler is registered.
    Continue,
    /// `CTRL_BREAK_EVENT` on Windows. Not available on Unix.
    CtrlBreak,
    /// `CTRL_CLOSE_EVENT` (console window closed) on Windows. Not available
    /// on Unix. Windows ends the process shortly after the chain returns.
    Close,
    /// `CTRL_LOGOFF_EVENT` on Windows (services only). Not available on Unix.
    Logoff,
    /// `CTRL_SHUTDOWN_EVENT` on Windows (services only). Not available on
    /// Unix. Windows ends the process shortly after the chain returns.
    Shutdown,
}

impl ProcessSignal {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 13] = [
        Self::Interrupt,
        Self::Terminate,
        Self::Hangup,
        Self::Quit,
        Self::WindowChange,
        Self::TerminalStop,
        Self::TerminalInput,
        Self::TerminalOutput,
        Self::Continue,
        Self::CtrlBreak,
        Self::Close,
        Self::Logoff,
        Self::Shutdown,
    ];

    /// Whether this host can deliver this kind. Registering an unavailable
    /// kind fails with [`io::ErrorKind::Unsupported`].
    pub fn is_supported(self) -> bool {
        self.raw_number().is_some()
    }

    /// The host's number for this kind: the signal number on Unix, the
    /// console control type on Windows. `None` when unavailable.
    pub fn raw_number(self) -> Option<i32> {
        crate::native_process_signal::raw_number(self)
    }

    /// The kind a host signal number or console control type names.
    pub fn from_raw_number(number: i32) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.raw_number() == Some(number))
    }
}

/// What a handler received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalInfo {
    signal: ProcessSignal,
    number: i32,
    code: Option<i32>,
    sender_pid: Option<u32>,
    sender_uid: Option<u32>,
}

impl SignalInfo {
    pub(crate) const fn new(
        signal: ProcessSignal,
        number: i32,
        code: Option<i32>,
        sender_pid: Option<u32>,
        sender_uid: Option<u32>,
    ) -> Self {
        Self {
            signal,
            number,
            code,
            sender_pid,
            sender_uid,
        }
    }

    /// The kind delivered.
    pub const fn signal(&self) -> ProcessSignal {
        self.signal
    }

    /// The raw signal number (Unix) or console control type (Windows).
    pub const fn number(&self) -> i32 {
        self.number
    }

    /// The raw `si_code` on Unix (`SI_USER` for `kill`, `SI_KERNEL` or a
    /// positive code for kernel-originated signals). `None` on Windows.
    pub const fn code(&self) -> Option<i32> {
        self.code
    }

    /// The sending process, when the host reports one: `si_pid` on Unix for
    /// a user-sent signal (`kill`, `raise`, `sigqueue`). `None` for
    /// kernel-originated signals and on Windows.
    pub const fn sender_pid(&self) -> Option<u32> {
        self.sender_pid
    }

    /// The sending process's real user id (`si_uid` on Unix), present
    /// exactly when [`sender_pid`](Self::sender_pid) is. `None` for
    /// kernel-originated signals and on Windows.
    pub const fn sender_uid(&self) -> Option<u32> {
        self.sender_uid
    }
}

/// A chained handler's verdict on one delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Disposition {
    /// Stop here: later handlers and the Windows default do not run.
    Handled,
    /// Pass the delivery to the next handler (see the module docs).
    NotHandled,
}

type ChainFn = dyn FnMut(&SignalInfo) -> Disposition + Send;

struct Entry {
    id: u64,
    signals: Vec<ProcessSignal>,
    removed: AtomicBool,
    handler: Mutex<Box<ChainFn>>,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static CHAIN: Mutex<Vec<Arc<Entry>>> = Mutex::new(Vec::new());

thread_local! {
    static RUNNING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn chain() -> MutexGuard<'static, Vec<Arc<Entry>>> {
    CHAIN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run the chain for one delivery; `true` when a handler handled it.
///
/// Called by the platform tree, never in signal context.
pub(crate) fn dispatch(info: &SignalInfo) -> bool {
    let entries: Vec<Arc<Entry>> = chain()
        .iter()
        .rev()
        .filter(|entry| entry.signals.contains(&info.signal))
        .cloned()
        .collect();
    for entry in entries {
        let mut handler = entry.handler.lock().unwrap_or_else(PoisonError::into_inner);
        if entry.removed.load(Ordering::Acquire) {
            continue;
        }
        let outer = RUNNING.with(|running| running.replace(entry.id));
        let verdict = handler(info);
        RUNNING.with(|running| running.set(outer));
        if verdict == Disposition::Handled {
            return true;
        }
    }
    false
}

fn validated(signals: &[ProcessSignal]) -> io::Result<Vec<ProcessSignal>> {
    if signals.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no signals to register",
        ));
    }
    let mut unique = Vec::with_capacity(signals.len());
    for signal in signals {
        if !signal.is_supported() {
            return Err(unsupported(*signal));
        }
        if !unique.contains(signal) {
            unique.push(*signal);
        }
    }
    Ok(unique)
}

fn unsupported(signal: ProcessSignal) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{signal:?} is not available on this host"),
    )
}

/// Run `handler` on a dedicated thread for every delivery of `signals`.
///
/// Needs no async runtime. The handler always counts as
/// [`Disposition::Handled`], so it ends the chain and suppresses the Windows
/// default action. Fails with [`io::ErrorKind::Unsupported`] for a kind this
/// host lacks and [`io::ErrorKind::InvalidInput`] for an empty list.
pub fn on_signal<F>(signals: &[ProcessSignal], mut handler: F) -> io::Result<SignalHandlerGuard>
where
    F: FnMut(&SignalInfo) + Send + 'static,
{
    on_signal_chained(signals, move |info| {
        handler(info);
        Disposition::Handled
    })
}

/// Like [`on_signal`], but `handler` decides whether the delivery continues
/// down the chain. See the module docs for the order.
pub fn on_signal_chained<F>(signals: &[ProcessSignal], handler: F) -> io::Result<SignalHandlerGuard>
where
    F: FnMut(&SignalInfo) -> Disposition + Send + 'static,
{
    let signals = validated(signals)?;
    for signal in &signals {
        crate::native_process_signal::install(*signal)?;
    }
    let entry = Arc::new(Entry {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        signals,
        removed: AtomicBool::new(false),
        handler: Mutex::new(Box::new(handler)),
    });
    let id = entry.id;
    chain().push(entry);
    Ok(SignalHandlerGuard { id })
}

/// Keeps an [`on_signal`] or [`on_signal_chained`] handler registered.
///
/// Dropping it unregisters the handler; once `drop` returns the handler is
/// never called again.
#[must_use = "dropping the guard unregisters the handler"]
pub struct SignalHandlerGuard {
    id: u64,
}

impl std::fmt::Debug for SignalHandlerGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalHandlerGuard").finish_non_exhaustive()
    }
}

impl Drop for SignalHandlerGuard {
    fn drop(&mut self) {
        let entry = {
            let mut entries = chain();
            let Some(index) = entries.iter().position(|entry| entry.id == self.id) else {
                return;
            };
            entries.remove(index)
        };
        entry.removed.store(true, Ordering::Release);
        // Wait out a call in progress on another thread; a handler dropping
        // its own guard must not wait on itself.
        if RUNNING.with(std::cell::Cell::get) != self.id {
            drop(entry.handler.lock());
        }
    }
}

/// Identifies one raw registration for [`unregister_raw`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RawRegistration(pub(crate) u64);

/// Register `action` to run for every delivery of `signal`, at the lowest
/// level the host offers.
///
/// Every raw action for a signal runs, oldest first, before the chained
/// handlers. Unlike them it is not unregistered on drop: keep the returned
/// id and pass it to [`unregister_raw`].
///
/// # Safety
///
/// On Unix `action` runs inside the signal handler, interrupting arbitrary
/// code on an arbitrary thread. It must be async-signal-safe: no allocation,
/// no locks, no `println!`, only atomics and the async-signal-safe system
/// calls (`write`, `kill`, ...). On Windows it runs on the console control
/// thread and has no such limit.
pub unsafe fn register_raw<F>(signal: ProcessSignal, action: F) -> io::Result<RawRegistration>
where
    F: Fn(&SignalInfo) + Send + Sync + 'static,
{
    if !signal.is_supported() {
        return Err(unsupported(signal));
    }
    // SAFETY: the caller upholds the async-signal-safety contract.
    unsafe { crate::native_process_signal::register_raw(signal, Box::new(action)) }
}

/// Remove a raw registration. Returns `false` if it was already removed.
///
/// Removing the last action does not restore the signal's default action.
pub fn unregister_raw(registration: RawRegistration) -> bool {
    crate::native_process_signal::unregister_raw(registration)
}

/// Set `flag` to `true` on every delivery of `signal`.
///
/// The flag is set inside the signal handler. The caller clears it.
pub fn register_flag(signal: ProcessSignal, flag: Arc<AtomicBool>) -> io::Result<RawRegistration> {
    // SAFETY: an atomic store is async-signal-safe.
    unsafe { register_raw(signal, move |_| flag.store(true, Ordering::SeqCst)) }
}

/// Add one to `counter` on every delivery of `signal`.
///
/// Deliveries the host coalesced count once.
pub fn register_counter(
    signal: ProcessSignal,
    counter: Arc<AtomicUsize>,
) -> io::Result<RawRegistration> {
    // SAFETY: an atomic add is async-signal-safe.
    unsafe {
        register_raw(signal, move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        })
    }
}

/// Send `signal` to `pid`.
///
/// On Unix `pid` is one process (never a group: `0` is refused with
/// [`io::ErrorKind::InvalidInput`]) and any Unix kind may be sent. On Windows
/// only [`ProcessSignal::CtrlBreak`] can be sent, and `pid` names a console
/// process group: a child spawned with
/// [`SpawnSpec::create_process_group`](crate::SpawnSpec::create_process_group),
/// or the calling process when it leads its own group. Other kinds fail with
/// [`io::ErrorKind::Unsupported`]. A missing target fails with
/// [`io::ErrorKind::NotFound`].
pub fn send(pid: u32, signal: ProcessSignal) -> io::Result<()> {
    if pid == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "PID 0 addresses a group",
        ));
    }
    crate::native_process_signal::send(pid, signal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(signal: ProcessSignal) -> SignalInfo {
        SignalInfo::new(signal, signal.raw_number().unwrap_or(-1), None, None, None)
    }

    /// The `nth` supported kind, so concurrent tests never share a chain.
    fn supported(nth: usize) -> ProcessSignal {
        ProcessSignal::ALL
            .into_iter()
            .filter(|kind| kind.is_supported())
            .nth(nth)
            .expect("every host supports at least two kinds")
    }

    #[test]
    fn raw_numbers_round_trip() {
        for kind in ProcessSignal::ALL {
            if let Some(number) = kind.raw_number() {
                assert_eq!(ProcessSignal::from_raw_number(number), Some(kind));
            }
        }
        assert!(ProcessSignal::Interrupt.is_supported());
    }

    #[test]
    fn job_control_kinds_are_unix_only() {
        // `Terminate` is the reference Unix-only kind.
        let unix = ProcessSignal::Terminate.is_supported();
        for kind in [
            ProcessSignal::TerminalStop,
            ProcessSignal::TerminalInput,
            ProcessSignal::TerminalOutput,
            ProcessSignal::Continue,
        ] {
            assert_eq!(kind.is_supported(), unix, "{kind:?}");
            assert_eq!(kind.raw_number().is_some(), unix, "{kind:?}");
        }
        let numbers: std::collections::HashSet<i32> = ProcessSignal::ALL
            .into_iter()
            .filter_map(ProcessSignal::raw_number)
            .collect();
        let supported = ProcessSignal::ALL
            .iter()
            .filter(|k| k.is_supported())
            .count();
        assert_eq!(numbers.len(), supported, "raw numbers are distinct");
    }

    #[test]
    fn signal_info_carries_sender_uid() {
        let kind = ProcessSignal::Interrupt;
        let sent = SignalInfo::new(kind, 2, Some(0), Some(42), Some(1000));
        assert_eq!(sent.sender_pid(), Some(42));
        assert_eq!(sent.sender_uid(), Some(1000));
        assert_eq!(info(kind).sender_uid(), None);
    }

    #[test]
    fn invalid_registrations_are_refused() {
        let empty = on_signal(&[], |_| {}).expect_err("empty");
        assert_eq!(empty.kind(), io::ErrorKind::InvalidInput);
        if let Some(kind) = ProcessSignal::ALL.into_iter().find(|k| !k.is_supported()) {
            let error = on_signal(&[kind], |_| {}).expect_err("unsupported");
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
            let error = register_flag(kind, Arc::default()).expect_err("unsupported");
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        }
        let error = send(0, ProcessSignal::Interrupt).expect_err("group");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    // Dispatch is driven directly so no real signal reaches the test harness.
    #[test]
    fn chain_runs_newest_first_and_stops_at_handled() {
        let kind = supported(0);
        let order = Arc::new(Mutex::new(Vec::new()));
        let log = |name: &'static str, verdict: Disposition| {
            let order = Arc::clone(&order);
            move |_: &SignalInfo| {
                order.lock().unwrap().push(name);
                verdict
            }
        };
        let oldest = on_signal_chained(&[kind], log("oldest", Disposition::Handled)).unwrap();
        let middle = on_signal_chained(&[kind], log("middle", Disposition::Handled)).unwrap();
        let newest = on_signal_chained(&[kind], log("newest", Disposition::NotHandled)).unwrap();
        assert!(dispatch(&info(kind)));
        assert_eq!(*order.lock().unwrap(), ["newest", "middle"]);

        drop(middle);
        order.lock().unwrap().clear();
        assert!(dispatch(&info(kind)));
        assert_eq!(*order.lock().unwrap(), ["newest", "oldest"]);

        drop(oldest);
        order.lock().unwrap().clear();
        assert!(!dispatch(&info(kind)), "only a NotHandled handler remains");
        drop(newest);
    }

    #[test]
    fn a_handler_may_drop_its_own_guard() {
        let kind = supported(1);
        let slot: Arc<Mutex<Option<SignalHandlerGuard>>> = Arc::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let guard = {
            let slot = Arc::clone(&slot);
            let calls = Arc::clone(&calls);
            on_signal_chained(&[kind], move |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                drop(slot.lock().unwrap().take());
                Disposition::NotHandled
            })
            .unwrap()
        };
        *slot.lock().unwrap() = Some(guard);
        dispatch(&info(kind));
        dispatch(&info(kind));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
