//! The lazy, depth-first engine behind a sequential [`DirectoryWalk`] and the
//! iterator every walk returns (kernal-api#673).
//!
//! The parallel engine reads directories ahead of the caller, so it cannot
//! stop reading a subtree the caller has decided to skip, defer a directory
//! until its contents are done, or bound how many directory handles it holds.
//! This engine reads one directory at a time on the iterating thread, which
//! is what `contents_first`, `max_open` and an I/O-saving
//! [`DirectoryWalkIter::skip_current_dir`] need. Its semantics follow
//! `walkdir`'s: pre-order unless `contents_first`, a directory that cannot be
//! read is yielded and then followed by its error item, and skipping pops the
//! directory currently being iterated.
//!
//! [`DirectoryWalk`]: super::DirectoryWalk

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;

use super::{symbolic_link_cycle, DirectoryEntry, FilterEntries, PruneDirectories};
use crate::NormalizedPath;

/// What the depth-first engine was configured with.
pub(super) struct DepthFirstOptions {
    pub(super) root: NormalizedPath,
    pub(super) follow_symbolic_links: bool,
    pub(super) follow_root_symbolic_link: bool,
    pub(super) include_hidden_entries: bool,
    pub(super) sorted: bool,
    pub(super) min_depth: usize,
    pub(super) max_depth: Option<usize>,
    pub(super) contents_first: bool,
    pub(super) max_open: usize,
    pub(super) prune_directories: Option<PruneDirectories>,
    pub(super) filter_entries: Option<FilterEntries>,
}

/// The children of one directory still to be yielded: an open handle, or,
/// once closed to respect `max_open` (or read whole to sort), a list.
enum Children {
    // Boxed: a Windows `ReadDir` is over 600 bytes.
    Open(Box<fs::ReadDir>),
    Listed(std::vec::IntoIter<io::Result<fs::DirEntry>>),
}

impl Children {
    fn next(&mut self) -> Option<io::Result<fs::DirEntry>> {
        match self {
            Self::Open(read_dir) => read_dir.next(),
            Self::Listed(list) => list.next(),
        }
    }

    fn close(&mut self) {
        if let Self::Open(read_dir) = self {
            let rest: Vec<_> = read_dir.by_ref().collect();
            *self = Self::Listed(rest.into_iter());
        }
    }
}

/// A directory being iterated.
struct Frame {
    path: NormalizedPath,
    children: Children,
    /// Its canonical path when links are followed, for cycle detection.
    canonical: Option<NormalizedPath>,
    /// The directory's own entry, held back until its contents are done
    /// when the walk is `contents_first`.
    deferred: Option<DirectoryEntry>,
}

pub(super) struct DepthFirst {
    options: DepthFirstOptions,
    started: bool,
    stack: Vec<Frame>,
    /// Index of the oldest frame whose handle is still open.
    oldest_open: usize,
    /// Deferred entries of directories skipped while `contents_first`, still
    /// owed to the caller.
    skipped: std::collections::VecDeque<DirectoryEntry>,
}

fn walk_io_error(path: &Path, error: &io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("IO error for operation on {}: {error}", path.display()),
    )
}

fn is_hidden(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| name.starts_with('.'))
}

impl DepthFirst {
    pub(super) fn new(options: DepthFirstOptions) -> Self {
        Self {
            options,
            started: false,
            stack: Vec::new(),
            oldest_open: 0,
            skipped: std::collections::VecDeque::new(),
        }
    }

    fn yieldable(&self, entry: &DirectoryEntry) -> bool {
        entry.depth >= self.options.min_depth
    }

    /// Stop iterating the directory on top of the stack. Its deferred entry,
    /// if any, is returned for yielding.
    fn pop(&mut self) -> Option<DirectoryEntry> {
        let frame = self.stack.pop()?;
        self.oldest_open = self.oldest_open.min(self.stack.len());
        frame.deferred
    }

    /// Stop reading the directory currently being iterated. Under
    /// `contents_first` its own entry is still yielded, next.
    pub(super) fn skip_current_dir(&mut self) {
        if let Some(entry) = self.pop() {
            self.skipped.push_back(entry);
        }
    }

    /// Start iterating `entry`, a directory, holding back its entry when the
    /// walk is `contents_first`. Returns the entry to yield now, if any.
    fn push(&mut self, entry: DirectoryEntry) -> Option<DirectoryEntry> {
        let path = entry.path.clone();
        let children = match fs::read_dir(&path) {
            Ok(read_dir) if self.options.sorted => {
                let mut list: Vec<_> = read_dir.collect();
                list.sort_by(|a, b| match (a, b) {
                    (Ok(a), Ok(b)) => a.file_name().cmp(&b.file_name()),
                    (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                    (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                    (Err(_), Err(_)) => std::cmp::Ordering::Equal,
                });
                Children::Listed(list.into_iter())
            }
            Ok(read_dir) => Children::Open(Box::new(read_dir)),
            // Yielded after the directory itself, as walkdir does.
            Err(error) => Children::Listed(vec![Err(error)].into_iter()),
        };
        if matches!(children, Children::Open(_))
            && self.stack.len() - self.oldest_open >= self.options.max_open
        {
            self.stack[self.oldest_open].children.close();
            self.oldest_open += 1;
        }
        let canonical = if self.options.follow_symbolic_links {
            NormalizedPath::canonicalize(&path).ok()
        } else {
            None
        };
        let (deferred, now) = if self.options.contents_first {
            (Some(entry), None)
        } else {
            (None, Some(entry))
        };
        self.stack.push(Frame {
            path,
            children,
            canonical,
            deferred,
        });
        now
    }

    fn descends(&self, entry: &DirectoryEntry) -> bool {
        entry.is_directory && self.options.max_depth.is_none_or(|max| entry.depth < max)
    }

    fn root(&mut self) -> Option<io::Result<DirectoryEntry>> {
        let root = self.options.root.clone();
        let followed = self.options.follow_symbolic_links || self.options.follow_root_symbolic_link;
        let metadata = if followed {
            fs::metadata(&root)
        } else {
            fs::symlink_metadata(&root)
        };
        let metadata = match metadata {
            Ok(metadata) => metadata,
            Err(error) => return Some(Err(walk_io_error(&root, &error))),
        };
        let file_type = metadata.file_type();
        let entry = DirectoryEntry {
            path: root,
            depth: 0,
            is_directory: file_type.is_dir(),
            is_file: file_type.is_file(),
            is_symbolic_link: file_type.is_symlink(),
            followed_symbolic_links: followed,
        };
        if self.descends(&entry) {
            self.push(entry).map(Ok)
        } else {
            Some(Ok(entry))
        }
    }

    /// Turn one child of the top directory into an item, or `None` when the
    /// child is hidden, pruned or filtered out.
    fn child(
        &mut self,
        child: io::Result<fs::DirEntry>,
        parent: &Path,
    ) -> Option<io::Result<DirectoryEntry>> {
        let child = match child {
            Ok(child) => child,
            Err(error) => return Some(Err(walk_io_error(parent, &error))),
        };
        let name = child.file_name();
        if !self.options.include_hidden_entries && is_hidden(&name) {
            return None;
        }
        let path = NormalizedPath::from_dir_entry(&child);
        let mut file_type = match child.file_type() {
            Ok(file_type) => file_type,
            Err(error) => return Some(Err(walk_io_error(&path, &error))),
        };
        let follow = self.options.follow_symbolic_links;
        let is_link = file_type.is_symlink();
        if follow && is_link {
            match fs::metadata(&path) {
                Ok(metadata) => file_type = metadata.file_type(),
                Err(error) => return Some(Err(walk_io_error(&path, &error))),
            }
        }
        let entry = DirectoryEntry {
            path,
            depth: self.stack.len(),
            is_directory: file_type.is_dir(),
            is_file: file_type.is_file(),
            is_symbolic_link: file_type.is_symlink(),
            followed_symbolic_links: follow,
        };
        if follow && is_link && entry.is_directory {
            if let Some(ancestor) = self.loops_to(&entry.path) {
                return Some(Err(symbolic_link_cycle(&entry.path, &ancestor)));
            }
        }
        if entry.is_directory {
            if let Some(keep) = &self.options.prune_directories {
                if !keep(&entry.path) {
                    return None;
                }
            }
        }
        if let Some(keep) = &self.options.filter_entries {
            if !keep(&entry) {
                return None;
            }
        }
        if self.descends(&entry) {
            self.push(entry).map(Ok)
        } else {
            Some(Ok(entry))
        }
    }

    fn loops_to(&self, link: &Path) -> Option<NormalizedPath> {
        let canonical = NormalizedPath::canonicalize(link).ok()?;
        self.stack
            .iter()
            .rev()
            .filter_map(|frame| frame.canonical.as_ref())
            .find(|ancestor| **ancestor == canonical)
            .cloned()
    }

    pub(super) fn next_item(&mut self) -> Option<io::Result<DirectoryEntry>> {
        if !self.started {
            self.started = true;
            if let Some(item) = self.root() {
                match &item {
                    Ok(entry) if !self.yieldable(entry) => {}
                    _ => return Some(item),
                }
            }
        }
        loop {
            if let Some(entry) = self.skipped.pop_front() {
                if self.yieldable(&entry) {
                    return Some(Ok(entry));
                }
                continue;
            }
            let frame = self.stack.last_mut()?;
            let parent = frame.path.clone();
            let Some(child) = frame.children.next() else {
                if let Some(entry) = self.pop() {
                    if self.yieldable(&entry) {
                        return Some(Ok(entry));
                    }
                }
                continue;
            };
            match self.child(child, &parent) {
                Some(Ok(entry)) if !self.yieldable(&entry) => {}
                Some(item) => return Some(item),
                None => {}
            }
        }
    }
}
