//! What macOS says about running out of things.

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

/// `OPEN_MAX` from `<sys/syslimits.h>`, which `libc` does not export.
const OPEN_MAX: libc::rlim_t = 10_240;

/// Raise the soft open-file limit as far as this host accepts. Never lowers it.
///
/// Darwin refuses a value above `kern.maxfilesperproc` with `EINVAL`, even
/// under an unlimited hard limit, so the target is clamped to it, and to
/// `OPEN_MAX` when that is refused too.
///
/// # Errors
/// Reports a refused limit call; the inherited limit stays in force.
pub fn raise_open_file_limit() -> io::Result<Option<OpenFileLimit>> {
    let limit = open_file_limit()?;
    let open_max = OPEN_MAX;
    let per_process = max_files_per_process().unwrap_or(open_max);
    let mut failure = None;
    for target in [per_process, open_max] {
        let target = target.min(limit.rlim_max);
        if limit.rlim_cur >= target {
            break;
        }
        match set_open_file_limit(libc::rlimit {
            rlim_cur: target,
            ..limit
        }) {
            Ok(()) => {
                return Ok(Some(OpenFileLimit {
                    inherited: limit.rlim_cur,
                    current: target,
                }))
            }
            Err(error) => failure = Some(error),
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(Some(OpenFileLimit {
            inherited: limit.rlim_cur,
            current: limit.rlim_cur,
        })),
    }
}

fn max_files_per_process() -> Option<libc::rlim_t> {
    let mut value: libc::c_int = 0;
    let mut length = std::mem::size_of::<libc::c_int>();
    // SAFETY: the name is NUL-terminated, `value` and `length` are live and
    // sized for an integer result, and no new value is written.
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.maxfilesperproc".as_ptr(),
            std::ptr::from_mut(&mut value).cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    libc::rlim_t::try_from(value)
        .ok()
        .filter(|limit| *limit > 0)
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
