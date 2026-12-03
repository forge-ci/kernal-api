//! Small long-lived spawn helper for Linux daemons (soldr#4309, zccache#2268).
//!
//! A `pre_exec` hook makes Rust's standard library `fork()` the whole calling
//! process instead of using `posix_spawn`. In a large, many-threaded daemon
//! every fork serializes on glibc's fork lock and copies the page tables under
//! `mmap_lock`, so child launches run one at a time.
//!
//! On Linux a process may opt in with [`enable_current_exe`]. That starts one
//! helper by `posix_spawn` of the process's own executable with [`HELPER_ENV`]
//! set. The executable's `main` must call [`run_if_requested`] before it starts
//! any thread. The single-threaded helper:
//!
//! - arms `PR_SET_PDEATHSIG(SIGKILL)` with a `getppid` race guard, so it dies
//!   with its owner;
//! - receives each launch request on a `SOCK_SEQPACKET` socketpair (`stdin`),
//!   carrying `argv`, `envp`, `cwd`, and options plus the reply socket and
//!   stdio descriptors via `SCM_RIGHTS`;
//! - forks from its small address space, applies the same containment guards
//!   (`setpgid`, `nice`, `PR_SET_PDEATHSIG(SIGTERM)` + race guard), and execs;
//! - sends back the pid, a `pidfd`, and any exec `errno`, then reaps the child
//!   and reports its raw wait status on the reply socket.
//!
//! Both [`crate::run_bounded_command`] and [`crate::SpawnSpec::spawn_session`]
//! route through the helper when it is enabled and alive, falling back to the
//! in-process spawn when unavailable or disabled via [`DISABLE_ENV`].
//!
//! On macOS and Windows these entry points are no-ops and launches keep using
//! the in-process path unchanged.

use std::io;
use std::process::Command;
use std::time::Duration;

use running_process::{ProcessError, RunOutput};

use crate::StreamMode;

/// Environment marker that turns the current executable into the helper.
pub const HELPER_ENV: &str = "KERNAL_API_SPAWN_HELPER";
/// Set to `1` to keep every launch in-process without starting the helper.
pub const DISABLE_ENV: &str = "KERNAL_API_SPAWN_HELPER_DISABLE";

/// Launch containment flags forwarded to the native spawn helper.
// Fields are consumed by the Linux spawn helper; non-Linux hosts use no-op stubs.
#[allow(dead_code)]
pub(crate) struct Launch {
    pub(crate) process_group: bool,
    pub(crate) kill_when_owner_dies: bool,
    pub(crate) kill_on_close: bool,
    pub(crate) nice: Option<i32>,
}

/// Requested standard-stream wiring for a helper-launched streaming session.
// Fields are consumed by the Linux spawn helper; non-Linux hosts use no-op stubs.
#[allow(dead_code)]
pub(crate) struct Streams {
    pub(crate) stdin: StreamMode,
    pub(crate) stdout: StreamMode,
    pub(crate) stderr: StreamMode,
}

/// Run the helper loop and exit if this process was started as the helper.
///
/// Call it first in `main`, before any thread exists. It returns immediately
/// in every non-helper process and on non-Linux hosts.
pub fn run_if_requested() {
    crate::native_spawn_helper::run_if_requested();
}

/// Start the helper from this process's own executable.
///
/// Idempotent; returns `Ok(())` when disabled via [`DISABLE_ENV`] or on
/// non-Linux hosts. Failure leaves launches on the in-process path.
pub fn enable_current_exe() -> io::Result<()> {
    crate::native_spawn_helper::enable_current_exe()
}

/// Start the helper with an explicit launch command.
///
/// Tests use this to re-enter their own harness. The command must reach
/// [`run_if_requested`]. Idempotent; no-op on non-Linux hosts.
pub fn enable_with_command(command: Command) -> io::Result<()> {
    crate::native_spawn_helper::enable_with_command(command)
}

/// The helper's process ID while it is alive, or `None` when inactive or
/// unsupported on this host.
pub fn helper_pid() -> Option<u32> {
    crate::native_spawn_helper::helper_pid()
}

/// Run a bounded command through the helper when available.
///
/// Returns `None` when the helper cannot accept the request (before anything
/// is spawned), so the caller falls back to the in-process runner.
pub(crate) fn run_bounded(
    command: &Command,
    clear_env: bool,
    timeout: Duration,
    output_limit: usize,
    kill_owner: bool,
    nice: Option<i32>,
) -> Option<Result<RunOutput, ProcessError>> {
    crate::native_spawn_helper::run_bounded(
        command,
        clear_env,
        timeout,
        output_limit,
        kill_owner,
        nice,
    )
}
