//! Process signals as POSIX signals, through the private signal-hook
//! registry Tokio already uses, so both chain instead of replacing each other.
//!
//! Raw actions are registry actions run in signal context. Chained handlers
//! share one registry action per signal that writes a fixed-size record to a
//! non-blocking self-pipe; one dispatcher thread reads it and runs the chain.
//!
//! Kept byte-identical to the macOS copy apart from the `si_code` values
//! (docs/platform-boundary.md prefers duplication over a neutral selector).

use std::collections::HashSet;
use std::io;
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::process_signal::{ProcessSignal, RawRegistration, SignalInfo};

/// `si_code` values that mean another process sent the signal, so `si_pid`
/// is meaningful: Darwin's `SI_USER` (`kill`) and `SI_QUEUE` (`sigqueue`),
/// which the `libc` crate does not name, plus the 0 that XNU reports for
/// `kill` in practice.
const USER_CODES: [libc::c_int; 3] = [0, 0x10001, 0x10002];

pub(crate) fn raw_number(signal: ProcessSignal) -> Option<i32> {
    match signal {
        ProcessSignal::Interrupt => Some(libc::SIGINT),
        ProcessSignal::Terminate => Some(libc::SIGTERM),
        ProcessSignal::Hangup => Some(libc::SIGHUP),
        ProcessSignal::Quit => Some(libc::SIGQUIT),
        ProcessSignal::WindowChange => Some(libc::SIGWINCH),
        ProcessSignal::TerminalStop => Some(libc::SIGTSTP),
        ProcessSignal::TerminalInput => Some(libc::SIGTTIN),
        ProcessSignal::TerminalOutput => Some(libc::SIGTTOU),
        ProcessSignal::Continue => Some(libc::SIGCONT),
        _ => None,
    }
}

fn info_from(signal: ProcessSignal, raw: &libc::siginfo_t) -> SignalInfo {
    let code = raw.si_code;
    // SAFETY: `si_pid` and `si_uid` are read only for codes whose union
    // member carries them.
    let sender = USER_CODES
        .contains(&code)
        .then(|| unsafe { (raw.si_pid(), raw.si_uid()) })
        .and_then(|(pid, uid)| u32::try_from(pid).ok().map(|pid| (pid, uid)));
    SignalInfo::new(
        signal,
        raw.si_signo,
        Some(code),
        sender.map(|(pid, _)| pid),
        sender.map(|(_, uid)| uid),
    )
}

const RECORD: usize = 5 * std::mem::size_of::<i32>();

struct Dispatcher {
    write_fd: libc::c_int,
    installed: Mutex<HashSet<i32>>,
}

static DISPATCHER: OnceLock<io::Result<Dispatcher>> = OnceLock::new();

fn cvt(result: libc::c_int) -> io::Result<libc::c_int> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn start_dispatcher() -> io::Result<Dispatcher> {
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for the two descriptors `pipe` writes.
    cvt(unsafe { libc::pipe(fds.as_mut_ptr()) })?;
    for fd in fds {
        // SAFETY: both descriptors were just created and are owned here.
        cvt(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) })?;
    }
    // A full pipe must drop a record, never block the signal handler.
    // SAFETY: as above.
    cvt(unsafe { libc::fcntl(fds[1], libc::F_SETFL, libc::O_NONBLOCK) })?;
    let read_fd = fds[0];
    std::thread::Builder::new()
        .name("kernal-process-signal".into())
        .spawn(move || dispatch_loop(read_fd))?;
    Ok(Dispatcher {
        write_fd: fds[1],
        installed: Mutex::new(HashSet::new()),
    })
}

fn dispatch_loop(read_fd: libc::c_int) {
    let mut record = [0_u8; RECORD];
    loop {
        // SAFETY: reads at most RECORD bytes into the owned buffer. Writes of
        // RECORD bytes (< PIPE_BUF) are atomic, so a read returns whole ones.
        let read = unsafe { libc::read(read_fd, record.as_mut_ptr().cast(), RECORD) };
        if read != RECORD as isize {
            if read == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        let field = |index: usize| {
            let start = index * 4;
            i32::from_ne_bytes([
                record[start],
                record[start + 1],
                record[start + 2],
                record[start + 3],
            ])
        };
        let Some(signal) = ProcessSignal::from_raw_number(field(0)) else {
            continue;
        };
        let sender = (field(2) == 1).then(|| field(3) as u32);
        let uid = sender.map(|_| field(4) as u32);
        let info = SignalInfo::new(signal, field(0), Some(field(1)), sender, uid);
        crate::process_signal::dispatch(&info);
    }
}

pub(crate) fn install(signal: ProcessSignal) -> io::Result<()> {
    let number = raw_number(signal).ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))?;
    let dispatcher = DISPATCHER
        .get_or_init(start_dispatcher)
        .as_ref()
        .map_err(|error| io::Error::new(error.kind(), error.to_string()))?;
    let mut installed = dispatcher
        .installed
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if installed.contains(&number) {
        return Ok(());
    }
    let write_fd = dispatcher.write_fd;
    let action = move |raw: &libc::siginfo_t| {
        let info = info_from(signal, raw);
        let fields = [
            info.number(),
            info.code().unwrap_or(0),
            i32::from(info.sender_pid().is_some()),
            info.sender_pid().unwrap_or(0) as i32,
            info.sender_uid().unwrap_or(0) as i32,
        ];
        let mut record = [0_u8; RECORD];
        for (index, field) in fields.iter().enumerate() {
            record[index * 4..index * 4 + 4].copy_from_slice(&field.to_ne_bytes());
        }
        // SAFETY: `write` is async-signal-safe; the descriptor lives for the
        // process. A full pipe drops the record (deliveries coalesce). errno
        // is saved and restored by the registry around actions.
        unsafe { libc::write(write_fd, record.as_ptr().cast(), RECORD) };
    };
    // SAFETY: the action only formats integers and calls `write`.
    unsafe { signal_hook_registry::register_sigaction(number, action) }?;
    installed.insert(number);
    Ok(())
}

pub(crate) type RawAction = Box<dyn Fn(&SignalInfo) + Send + Sync>;

static RAW: Mutex<Vec<(u64, signal_hook_registry::SigId)>> = Mutex::new(Vec::new());
static NEXT_RAW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// # Safety
///
/// `action` must be async-signal-safe.
pub(crate) unsafe fn register_raw(
    signal: ProcessSignal,
    action: RawAction,
) -> io::Result<RawRegistration> {
    let number = raw_number(signal).ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))?;
    // SAFETY: forwarded from the caller.
    let id = unsafe {
        signal_hook_registry::register_sigaction(number, move |raw| action(&info_from(signal, raw)))
    }?;
    let key = NEXT_RAW.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    RAW.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((key, id));
    Ok(RawRegistration(key))
}

pub(crate) fn unregister_raw(registration: RawRegistration) -> bool {
    let mut raw = RAW.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(index) = raw.iter().position(|(key, _)| *key == registration.0) else {
        return false;
    };
    let (_, id) = raw.remove(index);
    signal_hook_registry::unregister(id)
}

pub(crate) fn send(pid: u32, signal: ProcessSignal) -> io::Result<()> {
    let target = libc::pid_t::try_from(pid)
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "PID out of range"))?;
    let number = raw_number(signal).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{signal:?} is not available on this host"),
        )
    })?;
    // SAFETY: `target` is a single positive PID; `kill` takes plain integers.
    if unsafe { libc::kill(target, number) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    Err(match error.raw_os_error() {
        Some(libc::ESRCH) => io::Error::new(io::ErrorKind::NotFound, "no such process"),
        _ => error,
    })
}
