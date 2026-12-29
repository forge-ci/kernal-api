//! Linux filesystem-change-notification backend via direct `inotify(7)`.
//!
//! Replaces the `notify` crate on Linux with direct `libc::inotify_init1`,
//! `inotify_add_watch`, `inotify_rm_watch`, and `poll(2)` on a dedicated
//! background thread with a shutdown wake pipe.

use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::platform::fs_watch::{
    ChangeEvent, ChangeKind, EntryKind, RecursiveMode, RenameSide, RescanRequired,
    WatchNotification,
};
use crate::NormalizedPath;

const WATCH_MASK: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_DELETE_SELF
    | libc::IN_MODIFY
    | libc::IN_CLOSE_WRITE
    | libc::IN_ATTRIB
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_MOVE_SELF;

#[derive(Default)]
struct WatchTable {
    wd_to_entry: HashMap<i32, (NormalizedPath, bool)>,
    path_to_wd: HashMap<NormalizedPath, i32>,
    roots: HashMap<NormalizedPath, RecursiveMode>,
}

/// Watches filesystem paths for changes using Linux `inotify(7)`.
pub struct Watcher(std::panic::AssertUnwindSafe<WatcherInner>);

struct WatcherInner {
    inotify_fd: Arc<OwnedFd>,
    wake_write: OwnedFd,
    table: Arc<Mutex<WatchTable>>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Create a watcher that delivers notifications to `handler`.
    ///
    /// # Errors
    ///
    /// Returns an error if the host `inotify` instance or wake pipe cannot be created.
    pub fn new<F>(handler: F) -> io::Result<Self>
    where
        F: FnMut(io::Result<WatchNotification>) + Send + 'static,
    {
        // SAFETY: standard Linux syscall creating a non-blocking CLOEXEC inotify fd.
        let raw_ifd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw_ifd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_ifd` is a freshly created valid fd.
        let inotify_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(raw_ifd) });

        let mut pipe_fds = [0i32; 2];
        // SAFETY: `pipe_fds` has length 2.
        if unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe2` succeeded and returned two valid fds.
        let wake_read = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
        let wake_write = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };

        let table = Arc::new(Mutex::new(WatchTable::default()));
        let shutdown = Arc::new(AtomicBool::new(false));

        let worker_ifd = Arc::clone(&inotify_fd);
        let worker_table = Arc::clone(&table);
        let worker_shutdown = Arc::clone(&shutdown);
        let worker = std::thread::Builder::new()
            .name("kernal-fs-watch".into())
            .spawn(move || {
                watch_loop(
                    &worker_ifd,
                    &wake_read,
                    &worker_table,
                    &worker_shutdown,
                    handler,
                );
            })?;

        Ok(Self(std::panic::AssertUnwindSafe(WatcherInner {
            inotify_fd,
            wake_write,
            table,
            shutdown,
            worker: Some(worker),
        })))
    }

    /// Begin watching `path`. See [`RecursiveMode`] for directory scope.
    ///
    /// # Errors
    ///
    /// Returns an error if the path does not exist or cannot be watched.
    pub fn watch(&mut self, path: &Path, mode: RecursiveMode) -> io::Result<()> {
        let meta = std::fs::metadata(path)?;
        let recursive = mode == RecursiveMode::Recursive;
        let inner = &self.0 .0;
        let mut table = inner
            .table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        add_single_watch(inner.inotify_fd.as_raw_fd(), &mut table, path, recursive)?;
        table.roots.insert(NormalizedPath::from(path), mode);
        if recursive && meta.is_dir() {
            add_recursive_subdirs(inner.inotify_fd.as_raw_fd(), &mut table, path);
        }
        Ok(())
    }

    /// Stop watching `path`.
    ///
    /// # Errors
    ///
    /// Returns an error if `path` was not being watched, or if removing the watch fails.
    pub fn unwatch(&mut self, path: &Path) -> io::Result<()> {
        let inner = &self.0 .0;
        let mut table = inner
            .table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = NormalizedPath::from(path);
        let Some(mode) = table.roots.remove(&key) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("path is not being watched: {}", path.display()),
            ));
        };
        let to_remove: Vec<NormalizedPath> = if mode == RecursiveMode::Recursive {
            table
                .path_to_wd
                .keys()
                .filter(|p| p.starts_with(path))
                .cloned()
                .collect()
        } else {
            vec![key]
        };
        for target in to_remove {
            if let Some(wd) = table.path_to_wd.remove(&target) {
                table.wd_to_entry.remove(&wd);
                // SAFETY: `inotify_fd` and `wd` are valid watch descriptors.
                let _ = unsafe { libc::inotify_rm_watch(inner.inotify_fd.as_raw_fd(), wd) };
            }
        }
        Ok(())
    }
}

impl Drop for WatcherInner {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let byte = 1u8;
        // SAFETY: writes 1 byte to wake the poll loop.
        let _ = unsafe { libc::write(self.wake_write.as_raw_fd(), (&byte as *const u8).cast(), 1) };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn add_single_watch(
    ifd: i32,
    table: &mut WatchTable,
    path: &Path,
    recursive: bool,
) -> io::Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    // SAFETY: `ifd` is valid and `c_path` is NUL-terminated.
    let wd = unsafe { libc::inotify_add_watch(ifd, c_path.as_ptr(), WATCH_MASK) };
    if wd < 0 {
        return Err(io::Error::last_os_error());
    }
    let normalized = NormalizedPath::from(path);
    table
        .wd_to_entry
        .insert(wd, (normalized.clone(), recursive));
    table.path_to_wd.insert(normalized, wd);
    Ok(())
}

fn add_recursive_subdirs(ifd: i32, table: &mut WatchTable, root: &Path) {
    let mut stack = vec![NormalizedPath::from(root)];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() && !ft.is_symlink() {
                let sub = NormalizedPath::from_dir_entry(&entry);
                if add_single_watch(ifd, table, &sub, true).is_ok() {
                    stack.push(sub);
                }
            }
        }
    }
}

struct RawInotifyRecord {
    wd: i32,
    mask: u32,
    cookie: u32,
    name: Option<NormalizedPath>,
}

fn parse_inotify_buffer(buf: &[u8]) -> Vec<RawInotifyRecord> {
    let mut records = Vec::new();
    let header_size = std::mem::size_of::<libc::inotify_event>();
    let mut offset = 0;
    while offset + header_size <= buf.len() {
        // SAFETY: `buf` is aligned via `[u64; 512]` and `offset` stays aligned to `inotify_event`.
        let ev = unsafe {
            std::ptr::read_unaligned(buf.as_ptr().add(offset).cast::<libc::inotify_event>())
        };
        let name_len = ev.len as usize;
        let next = offset.saturating_add(header_size).saturating_add(name_len);
        if next > buf.len() {
            break;
        }
        let name = if name_len > 0 {
            let name_bytes = &buf[offset + header_size..next];
            let nul = name_bytes
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(name_bytes.len());
            if nul > 0 {
                let cstr = CStr::from_bytes_with_nul(&name_bytes[..=nul]).ok();
                cstr.map(|c| NormalizedPath::from(OsStr::from_bytes(c.to_bytes())))
            } else {
                None
            }
        } else {
            None
        };
        records.push(RawInotifyRecord {
            wd: ev.wd,
            mask: ev.mask,
            cookie: ev.cookie,
            name,
        });
        offset = next;
    }
    records
}

fn classify_mask(mask: u32, path: NormalizedPath) -> Option<WatchNotification> {
    if mask & libc::IN_Q_OVERFLOW != 0 {
        return Some(WatchNotification::RescanRequired(RescanRequired::new(
            false,
            Vec::new(),
        )));
    }
    if mask & libc::IN_IGNORED != 0 {
        return None;
    }
    let entry_kind = if mask & libc::IN_ISDIR != 0 {
        EntryKind::Folder
    } else {
        EntryKind::File
    };
    let kind = if mask & libc::IN_CREATE != 0 {
        ChangeKind::Created(entry_kind)
    } else if mask & (libc::IN_DELETE | libc::IN_DELETE_SELF) != 0 {
        ChangeKind::Removed(entry_kind)
    } else if mask & libc::IN_MOVED_FROM != 0 {
        ChangeKind::NameModified(RenameSide::From)
    } else if mask & libc::IN_MOVED_TO != 0 {
        ChangeKind::NameModified(RenameSide::To)
    } else if mask & libc::IN_MOVE_SELF != 0 {
        ChangeKind::NameModified(RenameSide::Unknown)
    } else if mask & (libc::IN_MODIFY | libc::IN_CLOSE_WRITE) != 0 {
        ChangeKind::ContentModified
    } else if mask & libc::IN_ATTRIB != 0 {
        ChangeKind::MetadataModified
    } else if mask & libc::IN_ACCESS != 0 {
        ChangeKind::Accessed
    } else {
        ChangeKind::Other
    };
    Some(WatchNotification::Change(ChangeEvent::new(
        kind,
        vec![path],
    )))
}

fn dispatch_records<F>(
    ifd: i32,
    table: &Mutex<WatchTable>,
    records: &[RawInotifyRecord],
    handler: &mut F,
) where
    F: FnMut(io::Result<WatchNotification>),
{
    let mut i = 0;
    while i < records.len() {
        let rec = &records[i];
        if rec.mask & libc::IN_Q_OVERFLOW != 0 {
            handler(Ok(WatchNotification::RescanRequired(RescanRequired::new(
                false,
                Vec::new(),
            ))));
            i += 1;
            continue;
        }
        let resolved = {
            let mut guard = table
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((base, recursive)) = guard.wd_to_entry.get(&rec.wd).cloned() else {
                i += 1;
                continue;
            };
            let full = match &rec.name {
                Some(name) => base.join(name),
                None => base,
            };
            if recursive
                && (rec.mask & libc::IN_ISDIR != 0)
                && (rec.mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0)
            {
                let _ = add_single_watch(ifd, &mut guard, &full, true);
                add_recursive_subdirs(ifd, &mut guard, &full);
            }
            full
        };
        if (rec.mask & libc::IN_MOVED_FROM != 0) && rec.cookie != 0 {
            if let Some(next_rec) = records.get(i + 1) {
                if (next_rec.mask & libc::IN_MOVED_TO != 0) && next_rec.cookie == rec.cookie {
                    let dest = {
                        let guard = table
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard
                            .wd_to_entry
                            .get(&next_rec.wd)
                            .map(|(b, _)| match &next_rec.name {
                                Some(n) => b.join(n),
                                None => b.clone(),
                            })
                    };
                    if let Some(to_path) = dest {
                        handler(Ok(WatchNotification::Change(ChangeEvent::new(
                            ChangeKind::NameModified(RenameSide::Both),
                            vec![resolved, to_path],
                        ))));
                        i += 2;
                        continue;
                    }
                }
            }
        }
        if let Some(notification) = classify_mask(rec.mask, resolved) {
            handler(Ok(notification));
        }
        i += 1;
    }
}

fn watch_loop<F>(
    inotify_fd: &OwnedFd,
    wake_read: &OwnedFd,
    table: &Mutex<WatchTable>,
    shutdown: &AtomicBool,
    mut handler: F,
) where
    F: FnMut(io::Result<WatchNotification>),
{
    let mut aligned_buf = [0u64; 512];
    while !shutdown.load(Ordering::Acquire) {
        let mut pfds = [
            libc::pollfd {
                fd: inotify_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_read.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `pfds` has 2 valid pollfd entries.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            handler(Err(err));
            break;
        }
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if pfds[0].revents & libc::POLLIN != 0 {
            // SAFETY: reads into `aligned_buf` byte slice.
            let n = unsafe {
                libc::read(
                    inotify_fd.as_raw_fd(),
                    aligned_buf.as_mut_ptr().cast(),
                    std::mem::size_of_val(&aligned_buf),
                )
            };
            if n > 0 {
                // SAFETY: `n` bytes were just read into `aligned_buf`.
                let bytes = unsafe {
                    std::slice::from_raw_parts(aligned_buf.as_ptr().cast::<u8>(), n as usize)
                };
                let records = parse_inotify_buffer(bytes);
                dispatch_records(inotify_fd.as_raw_fd(), table, &records, &mut handler);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn create_event_classifies_as_created_file() {
        let notif = classify_mask(libc::IN_CREATE, NormalizedPath::from("a.txt")).unwrap();
        let WatchNotification::Change(changed) = notif else {
            panic!("expected Change");
        };
        assert_eq!(changed.kind(), ChangeKind::Created(EntryKind::File));
        assert_eq!(changed.paths(), &[NormalizedPath::from("a.txt")]);
    }

    #[test]
    fn remove_event_classifies_as_removed_folder() {
        let notif = classify_mask(
            libc::IN_DELETE | libc::IN_ISDIR,
            NormalizedPath::from("dir"),
        )
        .unwrap();
        let WatchNotification::Change(changed) = notif else {
            panic!("expected Change");
        };
        assert_eq!(changed.kind(), ChangeKind::Removed(EntryKind::Folder));
    }

    #[test]
    fn data_modify_event_classifies_as_content_modified() {
        let notif = classify_mask(libc::IN_MODIFY, NormalizedPath::from("f")).unwrap();
        let WatchNotification::Change(changed) = notif else {
            panic!("expected Change");
        };
        assert_eq!(changed.kind(), ChangeKind::ContentModified);
    }

    #[test]
    fn rename_both_carries_the_from_to_pair_in_order() {
        let table = Mutex::new(WatchTable::default());
        table
            .lock()
            .unwrap()
            .wd_to_entry
            .insert(1, (NormalizedPath::from("."), false));
        let records = vec![
            RawInotifyRecord {
                wd: 1,
                mask: libc::IN_MOVED_FROM,
                cookie: 42,
                name: Some(NormalizedPath::from("old")),
            },
            RawInotifyRecord {
                wd: 1,
                mask: libc::IN_MOVED_TO,
                cookie: 42,
                name: Some(NormalizedPath::from("new")),
            },
        ];
        let mut out = Vec::new();
        dispatch_records(-1, &table, &records, &mut |r| out.push(r.unwrap()));
        assert_eq!(out.len(), 1);
        let WatchNotification::Change(changed) = &out[0] else {
            panic!("expected Change");
        };
        assert_eq!(changed.kind(), ChangeKind::NameModified(RenameSide::Both));
        assert_eq!(
            changed.paths(),
            &[NormalizedPath::from("./old"), NormalizedPath::from("./new")]
        );
    }

    #[test]
    fn overflow_mask_becomes_rescan_required_with_the_watch_still_alive() {
        let notification = classify_mask(libc::IN_Q_OVERFLOW, NormalizedPath::default()).unwrap();
        match notification {
            WatchNotification::RescanRequired(rescan) => assert!(!rescan.watch_lost()),
            WatchNotification::Change(_) => panic!("overflow must not become a Change"),
        }
    }

    #[test]
    fn watching_a_directory_reports_a_file_creation() {
        let directory = tempfile::tempdir().expect("temp directory");
        let (tx, rx) = std::sync::mpsc::channel();
        let mut watcher = Watcher::new(move |result| {
            let _ = tx.send(result);
        })
        .expect("create watcher");
        watcher
            .watch(directory.path(), RecursiveMode::NonRecursive)
            .expect("watch directory");

        let target = NormalizedPath::from(directory.path()).join("created.txt");
        std::fs::write(&target, b"hello").expect("write file");

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut saw_creation = false;
        while Instant::now() < deadline {
            let Ok(notification) = rx.recv_timeout(Duration::from_millis(200)) else {
                continue;
            };
            if let Ok(WatchNotification::Change(change)) = notification {
                if change
                    .paths()
                    .iter()
                    .any(|path| path.as_path() == Path::new(&target))
                {
                    saw_creation = true;
                    break;
                }
            }
        }
        assert!(
            saw_creation,
            "expected a change notification for the created file"
        );
    }
}
