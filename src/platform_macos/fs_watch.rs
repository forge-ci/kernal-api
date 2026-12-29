//! macOS filesystem-change-notification backend via direct `FSEvents`.
//!
//! Replaces the `notify` crate and `objc2-core-services` on macOS with direct
//! `CoreServices` `FSEventStream*` + GCD serial dispatch queue FFI.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::platform::fs_watch::{
    ChangeEvent, ChangeKind, EntryKind, RecursiveMode, RenameSide, RescanRequired,
    WatchNotification,
};
use crate::NormalizedPath;

type FSEventStreamRef = *mut c_void;
type CFArrayRef = *const c_void;
type CFStringRef = *const c_void;
type CFAllocatorRef = *const c_void;
type DispatchQueueRef = *mut c_void;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW: u64 = 0xFFFF_FFFF_FFFF_FFFF;
const K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER: u32 = 0x0000_0002;
const K_FS_EVENT_STREAM_CREATE_FLAG_FILE_EVENTS: u32 = 0x0000_0010;

const FLAG_MUST_SCAN_SUB_DIRS: u32 = 0x0000_0001;
const FLAG_USER_DROPPED: u32 = 0x0000_0002;
const FLAG_KERNEL_DROPPED: u32 = 0x0000_0004;
const FLAG_ITEM_CREATED: u32 = 0x0000_0100;
const FLAG_ITEM_REMOVED: u32 = 0x0000_0200;
const FLAG_ITEM_INODE_META_MOD: u32 = 0x0000_0400;
const FLAG_ITEM_RENAMED: u32 = 0x0000_0800;
const FLAG_ITEM_MODIFIED: u32 = 0x0000_1000;
const FLAG_ITEM_XATTR_MOD: u32 = 0x0000_8000;
const FLAG_ITEM_IS_FILE: u32 = 0x0001_0000;
const FLAG_ITEM_IS_DIR: u32 = 0x0002_0000;

#[repr(C)]
struct FSEventStreamContext {
    version: isize,
    info: *mut c_void,
    retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<unsafe extern "C" fn(*const c_void)>,
    copy_description: Option<unsafe extern "C" fn(*const c_void) -> CFStringRef>,
}

type FSEventStreamCallback = unsafe extern "C" fn(
    stream_ref: FSEventStreamRef,
    client_callback_info: *mut c_void,
    num_events: usize,
    event_paths: *mut c_void,
    event_flags: *const u32,
    event_ids: *const u64,
);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFArrayCreate(
        allocator: CFAllocatorRef,
        values: *const *const c_void,
        num_values: isize,
        callbacks: *const c_void,
    ) -> CFArrayRef;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventStreamCreate(
        allocator: CFAllocatorRef,
        callback: FSEventStreamCallback,
        context: *mut FSEventStreamContext,
        paths_to_watch: CFArrayRef,
        since_when: u64,
        latency: f64,
        flags: u32,
    ) -> FSEventStreamRef;
    fn FSEventStreamSetDispatchQueue(stream_ref: FSEventStreamRef, q: DispatchQueueRef);
    fn FSEventStreamStart(stream_ref: FSEventStreamRef) -> u8;
    fn FSEventStreamStop(stream_ref: FSEventStreamRef);
    fn FSEventStreamInvalidate(stream_ref: FSEventStreamRef);
    fn FSEventStreamRelease(stream_ref: FSEventStreamRef);
}

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> DispatchQueueRef;
    fn dispatch_release(object: *mut c_void);
}

type HandlerBox = Box<dyn FnMut(io::Result<WatchNotification>) + Send + 'static>;

struct CallbackState {
    handler: Mutex<HandlerBox>,
    roots: Mutex<HashMap<NormalizedPath, RecursiveMode>>,
}

fn path_in_scope(roots: &HashMap<NormalizedPath, RecursiveMode>, path: &Path) -> bool {
    for (root, mode) in roots {
        if path == root.as_path() {
            return true;
        }
        match mode {
            RecursiveMode::Recursive if path.starts_with(root) => return true,
            RecursiveMode::NonRecursive if path.parent() == Some(root.as_path()) => return true,
            _ => {}
        }
    }
    false
}

fn classify_fsevent(flags: u32, path: NormalizedPath) -> WatchNotification {
    if flags & (FLAG_MUST_SCAN_SUB_DIRS | FLAG_USER_DROPPED | FLAG_KERNEL_DROPPED) != 0 {
        return WatchNotification::RescanRequired(RescanRequired::new(false, vec![path]));
    }
    let entry_kind = if flags & FLAG_ITEM_IS_DIR != 0 {
        EntryKind::Folder
    } else if flags & FLAG_ITEM_IS_FILE != 0 {
        EntryKind::File
    } else {
        EntryKind::Unknown
    };
    let kind = if flags & FLAG_ITEM_RENAMED != 0 {
        ChangeKind::NameModified(RenameSide::Unknown)
    } else if flags & FLAG_ITEM_REMOVED != 0 {
        ChangeKind::Removed(entry_kind)
    } else if flags & FLAG_ITEM_CREATED != 0 {
        ChangeKind::Created(entry_kind)
    } else if flags & FLAG_ITEM_MODIFIED != 0 {
        ChangeKind::ContentModified
    } else if flags & (FLAG_ITEM_INODE_META_MOD | FLAG_ITEM_XATTR_MOD) != 0 {
        ChangeKind::MetadataModified
    } else {
        ChangeKind::Other
    };
    WatchNotification::Change(ChangeEvent::new(kind, vec![path]))
}

unsafe extern "C" fn fs_event_callback(
    _stream_ref: FSEventStreamRef,
    client_callback_info: *mut c_void,
    num_events: usize,
    event_paths: *mut c_void,
    event_flags: *const u32,
    _event_ids: *const u64,
) {
    if client_callback_info.is_null() || event_paths.is_null() || event_flags.is_null() {
        return;
    }
    // SAFETY: `client_callback_info` is a borrowed pointer to `Arc<CallbackState>` kept alive by `Watcher`.
    let state = unsafe { &*(client_callback_info as *const CallbackState) };
    let paths_ptr = event_paths.cast::<*const c_char>();
    let roots = state
        .roots
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut handler = state
        .handler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for idx in 0..num_events {
        // SAFETY: `event_paths` and `event_flags` have `num_events` elements.
        let c_path = unsafe { *paths_ptr.add(idx) };
        let flags = unsafe { *event_flags.add(idx) };
        if c_path.is_null() {
            continue;
        }
        let path_str = unsafe { CStr::from_ptr(c_path) }.to_string_lossy();
        let path = NormalizedPath::from(path_str.as_ref());
        if !path_in_scope(&roots, &path) {
            continue;
        }
        handler(Ok(classify_fsevent(flags, path)));
    }
}

/// Watches filesystem paths for changes using macOS `FSEvents`.
pub struct Watcher(std::panic::AssertUnwindSafe<WatcherInner>);

struct WatcherInner {
    state: Arc<CallbackState>,
    queue: DispatchQueueRef,
    stream: FSEventStreamRef,
}

// SAFETY: `queue` and `stream` are owned exclusively by `WatcherInner` and mutated only via `&mut self`.
unsafe impl Send for WatcherInner {}

impl Watcher {
    /// Create a watcher that delivers notifications to `handler`.
    ///
    /// # Errors
    ///
    /// Returns an error if the host dispatch queue cannot be initialized.
    pub fn new<F>(handler: F) -> io::Result<Self>
    where
        F: FnMut(io::Result<WatchNotification>) + Send + 'static,
    {
        // SAFETY: creates a serial GCD queue with a static C string label.
        let queue = unsafe { dispatch_queue_create(c"kernal.fs_watch".as_ptr(), std::ptr::null()) };
        if queue.is_null() {
            return Err(io::Error::other("dispatch_queue_create failed"));
        }
        Ok(Self(std::panic::AssertUnwindSafe(WatcherInner {
            state: Arc::new(CallbackState {
                handler: Mutex::new(Box::new(handler)),
                roots: Mutex::new(HashMap::new()),
            }),
            queue,
            stream: std::ptr::null_mut(),
        })))
    }

    /// Begin watching `path`. See [`RecursiveMode`] for directory scope.
    ///
    /// # Errors
    ///
    /// Returns an error if `path` does not exist or FSEvents fails to start.
    pub fn watch(&mut self, path: &Path, mode: RecursiveMode) -> io::Result<()> {
        let canonical = NormalizedPath::canonicalize(path)?;
        self.0
             .0
            .state
            .roots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(canonical, mode);
        self.0 .0.rebuild_stream()
    }

    /// Stop watching `path`.
    ///
    /// # Errors
    ///
    /// Returns an error if `path` was not being watched.
    pub fn unwatch(&mut self, path: &Path) -> io::Result<()> {
        let key = NormalizedPath::canonicalize(path).unwrap_or_else(|_| NormalizedPath::from(path));
        let removed = self
            .0
             .0
            .state
            .roots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
        if removed.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("path is not being watched: {}", path.display()),
            ));
        }
        self.0 .0.rebuild_stream()
    }
}

impl WatcherInner {
    fn stop_stream(&mut self) {
        if !self.stream.is_null() {
            // SAFETY: `self.stream` was created by `FSEventStreamCreate`.
            unsafe {
                FSEventStreamStop(self.stream);
                FSEventStreamInvalidate(self.stream);
                FSEventStreamRelease(self.stream);
            }
            self.stream = std::ptr::null_mut();
        }
    }

    fn rebuild_stream(&mut self) -> io::Result<()> {
        self.stop_stream();
        let paths: Vec<NormalizedPath> = self
            .state
            .roots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        if paths.is_empty() {
            return Ok(());
        }
        // SAFETY: constructs CFString/CFArray values, starts FSEventStream, and releases CF objects.
        unsafe {
            let mut cf_strings: Vec<CFStringRef> = Vec::with_capacity(paths.len());
            for path in &paths {
                let s = path.to_string_lossy();
                let bytes = s.as_bytes();
                let cf_str = CFStringCreateWithBytes(
                    std::ptr::null(),
                    bytes.as_ptr(),
                    bytes.len() as isize,
                    K_CF_STRING_ENCODING_UTF8,
                    0,
                );
                if cf_str.is_null() {
                    for prev in cf_strings {
                        CFRelease(prev);
                    }
                    return Err(io::Error::other("CFStringCreateWithBytes failed"));
                }
                cf_strings.push(cf_str);
            }
            let cf_array = CFArrayCreate(
                std::ptr::null(),
                cf_strings.as_ptr(),
                cf_strings.len() as isize,
                std::ptr::addr_of!(kCFTypeArrayCallBacks),
            );
            for cf_str in cf_strings {
                CFRelease(cf_str);
            }
            if cf_array.is_null() {
                return Err(io::Error::other("CFArrayCreate failed"));
            }
            let mut ctx = FSEventStreamContext {
                version: 0,
                info: Arc::as_ptr(&self.state) as *mut c_void,
                retain: None,
                release: None,
                copy_description: None,
            };
            let stream = FSEventStreamCreate(
                std::ptr::null(),
                fs_event_callback,
                &mut ctx,
                cf_array,
                K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW,
                0.05,
                K_FS_EVENT_STREAM_CREATE_FLAG_FILE_EVENTS | K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER,
            );
            CFRelease(cf_array);
            if stream.is_null() {
                return Err(io::Error::other("FSEventStreamCreate failed"));
            }
            FSEventStreamSetDispatchQueue(stream, self.queue);
            if FSEventStreamStart(stream) == 0 {
                FSEventStreamInvalidate(stream);
                FSEventStreamRelease(stream);
                return Err(io::Error::other("FSEventStreamStart failed"));
            }
            self.stream = stream;
        }
        Ok(())
    }
}

impl Drop for WatcherInner {
    fn drop(&mut self) {
        self.stop_stream();
        if !self.queue.is_null() {
            // SAFETY: `self.queue` was created by `dispatch_queue_create`.
            unsafe { dispatch_release(self.queue) };
            self.queue = std::ptr::null_mut();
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
        let notif = classify_fsevent(
            FLAG_ITEM_CREATED | FLAG_ITEM_IS_FILE,
            NormalizedPath::from("a.txt"),
        );
        let WatchNotification::Change(changed) = notif else {
            panic!("expected Change");
        };
        assert_eq!(changed.kind(), ChangeKind::Created(EntryKind::File));
        assert_eq!(changed.paths(), &[NormalizedPath::from("a.txt")]);
    }

    #[test]
    fn remove_event_classifies_as_removed_folder() {
        let notif = classify_fsevent(
            FLAG_ITEM_REMOVED | FLAG_ITEM_IS_DIR,
            NormalizedPath::from("dir"),
        );
        let WatchNotification::Change(changed) = notif else {
            panic!("expected Change");
        };
        assert_eq!(changed.kind(), ChangeKind::Removed(EntryKind::Folder));
    }

    #[test]
    fn data_modify_event_classifies_as_content_modified() {
        let notif = classify_fsevent(
            FLAG_ITEM_MODIFIED | FLAG_ITEM_IS_FILE,
            NormalizedPath::from("f"),
        );
        let WatchNotification::Change(changed) = notif else {
            panic!("expected Change");
        };
        assert_eq!(changed.kind(), ChangeKind::ContentModified);
    }

    #[test]
    fn rescan_flag_becomes_rescan_required_with_the_watch_still_alive() {
        let notification = classify_fsevent(FLAG_MUST_SCAN_SUB_DIRS, NormalizedPath::from("root"));
        match notification {
            WatchNotification::RescanRequired(rescan) => assert!(!rescan.watch_lost()),
            WatchNotification::Change(_) => panic!("rescan flag must not become a Change"),
        }
    }

    #[test]
    fn watching_a_directory_reports_a_file_creation() {
        let directory = tempfile::tempdir().expect("temp directory");
        let root =
            NormalizedPath::canonicalize(directory.path()).expect("canonicalize temp directory");
        let (tx, rx) = std::sync::mpsc::channel();
        let mut watcher = Watcher::new(move |result| {
            let _ = tx.send(result);
        })
        .expect("create watcher");
        watcher
            .watch(&root, RecursiveMode::NonRecursive)
            .expect("watch directory");

        let target = root.join("created.txt");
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
