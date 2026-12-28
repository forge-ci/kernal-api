//! Process signals as console control events.
//!
//! One `SetConsoleCtrlHandler` routine, installed on first registration,
//! runs every raw action for the event (oldest first) and then the neutral
//! chain on the thread Windows creates for the event. It returns `TRUE` only
//! when a chained handler handled the event, so `FALSE` falls through to
//! console handlers registered before it and then to the system default.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use windows_sys::core::BOOL;
use windows_sys::Win32::System::Console::{
    GenerateConsoleCtrlEvent, SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT,
    CTRL_C_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
};

use crate::process_signal::{ProcessSignal, RawRegistration, SignalInfo};

pub(crate) fn raw_number(signal: ProcessSignal) -> Option<i32> {
    let event = match signal {
        ProcessSignal::Interrupt => CTRL_C_EVENT,
        ProcessSignal::CtrlBreak => CTRL_BREAK_EVENT,
        ProcessSignal::Close => CTRL_CLOSE_EVENT,
        ProcessSignal::Logoff => CTRL_LOGOFF_EVENT,
        ProcessSignal::Shutdown => CTRL_SHUTDOWN_EVENT,
        _ => return None,
    };
    i32::try_from(event).ok()
}

pub(crate) type RawAction = Box<dyn Fn(&SignalInfo) + Send + Sync>;

struct Raw {
    key: u64,
    signal: ProcessSignal,
    action: Arc<RawAction>,
}

static RAW: Mutex<Vec<Raw>> = Mutex::new(Vec::new());
static NEXT_RAW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static INSTALLED: std::sync::OnceLock<Result<(), i32>> = std::sync::OnceLock::new();

unsafe extern "system" fn console_routine(ctrl_type: u32) -> BOOL {
    let Some(signal) = i32::try_from(ctrl_type)
        .ok()
        .and_then(ProcessSignal::from_raw_number)
    else {
        return 0;
    };
    let info = SignalInfo::new(signal, ctrl_type as i32, None, None, None);
    let actions: Vec<Arc<RawAction>> = RAW
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|raw| raw.signal == signal)
        .map(|raw| Arc::clone(&raw.action))
        .collect();
    for action in actions {
        action(&info);
    }
    BOOL::from(crate::process_signal::dispatch(&info))
}

fn ensure_installed() -> io::Result<()> {
    let installed = INSTALLED.get_or_init(|| {
        // SAFETY: `console_routine` has the `system` ABI and lives for the
        // process lifetime; it is never removed.
        if unsafe { SetConsoleCtrlHandler(Some(console_routine), 1) } == 0 {
            Err(io::Error::last_os_error().raw_os_error().unwrap_or(0))
        } else {
            Ok(())
        }
    });
    (*installed).map_err(io::Error::from_raw_os_error)
}

pub(crate) fn install(signal: ProcessSignal) -> io::Result<()> {
    raw_number(signal).ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))?;
    ensure_installed()
}

/// # Safety
///
/// No extra requirement on Windows: actions run on the console thread.
pub(crate) unsafe fn register_raw(
    signal: ProcessSignal,
    action: RawAction,
) -> io::Result<RawRegistration> {
    install(signal)?;
    let key = NEXT_RAW.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    RAW.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(Raw {
            key,
            signal,
            action: Arc::new(action),
        });
    Ok(RawRegistration(key))
}

pub(crate) fn unregister_raw(registration: RawRegistration) -> bool {
    let mut raw = RAW.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(index) = raw.iter().position(|raw| raw.key == registration.0) else {
        return false;
    };
    raw.remove(index);
    true
}

pub(crate) fn send(pid: u32, signal: ProcessSignal) -> io::Result<()> {
    if signal != ProcessSignal::CtrlBreak {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{signal:?} cannot be sent on this host"),
        ));
    }
    // SAFETY: only a numeric process-group id crosses the call.
    if unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) } != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // ERROR_INVALID_PARAMETER: no such console process group.
    Err(if error.raw_os_error() == Some(87) {
        io::Error::new(io::ErrorKind::NotFound, "no such console process group")
    } else {
        error
    })
}
