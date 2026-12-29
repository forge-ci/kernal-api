//! Linux descriptor-anchored scratch directory cleanup.
//!
//! Keeps an open directory descriptor (`O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`)
//! so cleanup stays attached to the original directory even if an ancestor is
//! renamed, without following symlinks inside the tree.

use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::NormalizedPath;

pub(crate) struct Anchor(OwnedFd);

impl Anchor {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let c_path = path_to_cstring(path)?;
        let fd = open_dir_nofollow(libc::AT_FDCWD, &c_path)?;
        Ok(Self(fd))
    }

    pub(crate) fn remove(self) -> io::Result<()> {
        remove_dir_contents(self.0.as_raw_fd())?;
        let target_id = fstat_identity(self.0.as_raw_fd())?;
        let current = current_path(self.0.as_raw_fd())?;
        let (Some(parent), Some(name)) = (current.parent(), current.file_name()) else {
            return Err(io::Error::other(
                "scratch directory anchor has no parent path",
            ));
        };
        let parent_fd = open_dir_nofollow(libc::AT_FDCWD, &path_to_cstring(parent)?)?;
        let c_name = os_str_to_cstring(name)?;
        let candidate_id = fstatat_identity(parent_fd.as_raw_fd(), &c_name)?;
        if candidate_id != target_id {
            return Err(io::Error::other(
                "scratch directory changed while resolving parent for removal",
            ));
        }
        // SAFETY: parent_fd is a valid open directory fd and c_name is a NUL-terminated entry name.
        if unsafe { libc::unlinkat(parent_fd.as_raw_fd(), c_name.as_ptr(), libc::AT_REMOVEDIR) }
            != 0
        {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::NotFound {
                return Err(error);
            }
        }
        drop(self);
        Ok(())
    }
}

fn path_to_cstring(path: &Path) -> io::Result<CString> {
    os_str_to_cstring(path.as_os_str())
}

fn os_str_to_cstring(text: &OsStr) -> io::Result<CString> {
    CString::new(text.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains an interior NUL byte",
        )
    })
}

fn open_dir_nofollow(parent_fd: libc::c_int, name: &CStr) -> io::Result<OwnedFd> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: parent_fd is either AT_FDCWD or a valid open directory fd; name is NUL-terminated.
    let raw = unsafe { libc::openat(parent_fd, name.as_ptr(), flags) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a newly owned valid file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn fstat_identity(fd: libc::c_int) -> io::Result<(libc::dev_t, libc::ino_t)> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fd is live and stat is a valid writable libc::stat buffer.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstat succeeded and initialized stat.
    let stat = unsafe { stat.assume_init() };
    Ok((stat.st_dev, stat.st_ino))
}

fn fstatat_identity(dir_fd: libc::c_int, name: &CStr) -> io::Result<(libc::dev_t, libc::ino_t)> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: dir_fd is live, name is NUL-terminated, and stat is writable.
    if unsafe {
        libc::fstatat(
            dir_fd,
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat succeeded and initialized stat.
    let stat = unsafe { stat.assume_init() };
    Ok((stat.st_dev, stat.st_ino))
}

fn current_path(fd: libc::c_int) -> io::Result<NormalizedPath> {
    NormalizedPath::read_link(Path::new(&format!("/proc/self/fd/{fd}")))
}

fn read_dir_entries(dir_fd: libc::c_int) -> io::Result<Vec<CString>> {
    // SAFETY: dup duplicates a live directory descriptor; fdopendir takes ownership of the dup.
    let dup_fd = unsafe { libc::fcntl(dir_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: dup_fd is a newly duplicated descriptor owned exclusively by this call.
    let dir = unsafe { libc::fdopendir(dup_fd) };
    if dir.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: fdopendir failed so dup_fd is still unowned and must be closed.
        unsafe { libc::close(dup_fd) };
        return Err(error);
    }
    struct DirGuard(*mut libc::DIR);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            // SAFETY: self.0 was returned by fdopendir and closed once here.
            unsafe { libc::closedir(self.0) };
        }
    }
    let guard = DirGuard(dir);
    // Reset to the start in case this descriptor was previously iterated.
    // SAFETY: guard.0 is a live DIR stream.
    unsafe { libc::rewinddir(guard.0) };

    let mut entries = Vec::new();
    loop {
        // SAFETY: clearing errno before readdir distinguishes end-of-stream from error.
        unsafe { *libc::__errno_location() = 0 };
        // SAFETY: guard.0 is a valid DIR pointer owned solely by this function.
        let entry = unsafe { libc::readdir(guard.0) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error().unwrap_or(0) != 0 {
                return Err(error);
            }
            break;
        }
        // SAFETY: d_name is NUL-terminated within the valid dirent returned by readdir.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let bytes = name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        entries.push(name.to_owned());
    }
    Ok(entries)
}

fn remove_dir_contents(dir_fd: libc::c_int) -> io::Result<()> {
    for name in read_dir_entries(dir_fd)? {
        let mut stat = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: dir_fd is live and name is a NUL-terminated child entry name.
        if unsafe {
            libc::fstatat(
                dir_fd,
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                continue;
            }
            return Err(error);
        }
        // SAFETY: fstatat succeeded and initialized stat.
        let stat = unsafe { stat.assume_init() };
        let is_dir = (stat.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let unlink_flags = if is_dir {
            let child_fd = match open_dir_nofollow(dir_fd, &name) {
                Ok(fd) => fd,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            remove_dir_contents(child_fd.as_raw_fd())?;
            libc::AT_REMOVEDIR
        } else {
            0
        };
        // SAFETY: dir_fd is live and name is a NUL-terminated child entry name.
        if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), unlink_flags) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::NotFound {
                return Err(error);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_survives_ancestor_rename_and_cleans_original() {
        let root = tempfile::tempdir().unwrap();
        let root_path = NormalizedPath::from(root.path());
        let parent = root_path.join("parent");
        let scratch = parent.join("scratch");
        std::fs::create_dir_all(scratch.join("nested")).unwrap();
        std::fs::write(scratch.join("nested").join("partial"), b"owned").unwrap();
        let anchor = Anchor::open(&scratch).unwrap();

        let moved = root_path.join("moved");
        std::fs::rename(&parent, &moved).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("keep"), b"unrelated").unwrap();

        anchor.remove().unwrap();
        assert!(!moved.join("scratch").exists());
        assert_eq!(std::fs::read(scratch.join("keep")).unwrap(), b"unrelated");
    }

    #[test]
    fn anchor_does_not_follow_symlinks_during_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let root_path = NormalizedPath::from(root.path());
        let outside = root_path.join("outside");
        let scratch = root_path.join("scratch");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("precious"), b"stay").unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::os::unix::fs::symlink(&outside, scratch.join("link")).unwrap();

        let anchor = Anchor::open(&scratch).unwrap();
        anchor.remove().unwrap();
        assert!(!scratch.exists());
        assert_eq!(std::fs::read(outside.join("precious")).unwrap(), b"stay");
    }
}
