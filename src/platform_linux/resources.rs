//! What Linux says about running out of things.

use std::io;
use std::path::Path;

use crate::platform::resources::{InodeCapacity, OpenFileLimit};

fn open_file_limit() -> io::Result<libc::rlimit> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is live, writable storage for the duration of the call.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(limit)
}

fn set_open_file_limit(limit: libc::rlimit) -> io::Result<()> {
    // SAFETY: `limit` is a live, initialised `rlimit` for the duration of the call.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Raise the soft open-file limit to the hard limit. Never lowers it.
///
/// # Errors
/// Reports a refused limit call; the inherited limit stays in force.
pub fn raise_open_file_limit() -> io::Result<Option<OpenFileLimit>> {
    let limit = open_file_limit()?;
    if limit.rlim_cur < limit.rlim_max {
        set_open_file_limit(libc::rlimit {
            rlim_cur: limit.rlim_max,
            ..limit
        })?;
    }
    Ok(Some(OpenFileLimit {
        inherited: limit.rlim_cur,
        current: limit.rlim_max.max(limit.rlim_cur),
    }))
}

/// Whether this error means the process or the system is out of descriptors.
///
/// `EMFILE` is this process's limit and `ENFILE` the system's. A caller sheds
/// load for either, so both answer the same question.
pub fn signals_fd_exhaustion(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EMFILE | libc::ENFILE))
}

/// Whether this error means the filesystem is out of space.
///
/// `EDQUOT` is a quota rather than a full disk, but the caller can do nothing
/// different about it: the write will not succeed until something is freed.
pub fn signals_storage_exhaustion(error: &io::Error) -> bool {
    if matches!(error.kind(), io::ErrorKind::StorageFull) {
        return true;
    }
    matches!(error.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
}

/// One error this host would report for descriptor exhaustion.
pub fn fd_exhaustion_error() -> io::Error {
    io::Error::from_raw_os_error(libc::EMFILE)
}

/// One error this host would report for storage exhaustion.
pub fn storage_exhaustion_error() -> io::Error {
    io::Error::from_raw_os_error(libc::ENOSPC)
}

/// Probe inode capacity for the filesystem containing `path`.
///
/// Inode exhaustion matters here in a way it does not on Windows: a filesystem
/// with a fixed inode table (ext4 most prominently) can fail writes with
/// `ENOSPC` while plenty of bytes remain free. A filesystem that reports an
/// empty table -- btrfs, and others that allocate inodes dynamically -- has
/// nothing to run out of, and is reported as not applicable rather than as
/// zero of zero.
pub fn inode_capacity(path: &Path) -> io::Result<Option<InodeCapacity>> {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    // SAFETY: an all-zero `statvfs` is a valid one; the call fills it.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a NUL-terminated path alive for the call, and
    // `stats` is valid writable storage of exactly the expected type.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if stats.f_files == 0 {
        return Ok(None);
    }
    // fsfilcnt_t is u64 on Linux but u32 on macOS; keep explicit casts.
    #[allow(clippy::unnecessary_cast)]
    Ok(Some(InodeCapacity {
        total: stats.f_files as u64,
        free: stats.f_favail as u64,
    }))
}

/// Total capacity, in bytes, of the filesystem containing `path`.
pub fn total_space(path: &Path) -> io::Result<u64> {
    let stats = probe_statvfs(path)?;
    // fsblkcnt_t and the block-size fields are u64 on Linux but narrower on
    // macOS; keep explicit casts so both hosts share this body.
    #[allow(clippy::unnecessary_cast)]
    Ok(stats.f_blocks as u64 * stats.f_frsize as u64)
}

/// Space available to this (unprivileged) caller, in bytes, on the
/// filesystem containing `path`.
///
/// This is `f_bavail`, not `f_bfree`: the two differ by the blocks a host
/// reserves for its superuser, and a caller sizing a write cares about what
/// it can actually use, not what is free in the abstract.
pub fn available_space(path: &Path) -> io::Result<u64> {
    let stats = probe_statvfs(path)?;
    #[allow(clippy::unnecessary_cast)]
    Ok(stats.f_bavail as u64 * stats.f_frsize as u64)
}

/// `statvfs` the filesystem containing `path`, for [`total_space`] and
/// [`available_space`].
fn probe_statvfs(path: &Path) -> io::Result<libc::statvfs> {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    // SAFETY: an all-zero `statvfs` is a valid one; the call fills it.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a NUL-terminated path alive for the call, and
    // `stats` is valid writable storage of exactly the expected type.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{CommandEnvExt, EnvKey};

    /// The limit is process-wide, so each of these tests reruns itself alone.
    fn in_child(test: &str) -> bool {
        if EnvKey::KernalApiLimitTestChild.is_set() {
            return true;
        }
        let name = format!("{}::{test}", module_path!());
        let name = name.split_once("::").expect("crate prefix").1;
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([name, "--exact", "--nocapture", "--test-threads=1"])
            .env_key(EnvKey::KernalApiLimitTestChild, "1")
            .output()
            .expect("run the test in its own process");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    fn set_soft_limit(soft: libc::rlim_t) {
        let limit = open_file_limit().expect("limits");
        set_open_file_limit(libc::rlimit {
            rlim_cur: soft,
            ..limit
        })
        .expect("set the soft limit");
    }

    #[test]
    fn the_soft_limit_is_raised_to_the_hard_limit() {
        if !in_child("the_soft_limit_is_raised_to_the_hard_limit") {
            return;
        }
        let hard = open_file_limit().expect("limits").rlim_max;
        set_soft_limit(64);
        let raised = raise_open_file_limit().expect("raise").expect("a limit");
        assert_eq!((raised.inherited, raised.current), (64, hard));
        assert_eq!(open_file_limit().expect("limits").rlim_cur, hard);
    }

    #[test]
    fn accept_recovers_once_descriptors_are_free_again() {
        if !in_child("accept_recovers_once_descriptors_are_free_again") {
            return;
        }
        let runtime = crate::async_engine::RuntimeBuilder::current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let outcome = runtime.run_within(
            async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind");
                let address = listener.local_addr().expect("address");
                let _client = std::net::TcpStream::connect(address).expect("queued client");
                set_soft_limit(64);
                let mut held = Vec::new();
                let full = loop {
                    match std::fs::File::open("/dev/null") {
                        Ok(file) => held.push(file),
                        Err(error) => break error,
                    }
                };
                assert!(signals_fd_exhaustion(&full), "{full}");

                let mut attempts = 0;
                let mut supervisor = crate::accept::AcceptSupervisor::new("test");
                let accepted = supervisor
                    .accept(|| {
                        attempts += 1;
                        if attempts == 3 {
                            held.clear();
                        }
                        listener.accept()
                    })
                    .await;
                assert!(accepted.is_ok(), "{:?}", accepted.err());
                assert_eq!(attempts, 3, "two attempts met EMFILE");
            },
            std::time::Duration::from_secs(30),
        );
        outcome.expect("recovers in time");
    }
}
