//! Pure-Rust parallel directory-walk engine replacing `jwalk`.
//!
//! Uses a lazy process-wide worker pool for [`DirectoryWalkParallelism::SharedPool`]
//! (honoring `RAYON_NUM_THREADS` and `SHARED_POOL_BUSY_TIMEOUT` -> `ResourceBusy`)
//! and an isolated pool for [`DirectoryWalkParallelism::DedicatedPool`].
//! Preserves deterministic pre-order when `sorted` is enabled, symlink-cycle
//! detection, root-symlink aliasing, and directory/entry pruning predicates.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{
    symbolic_link_cycle, DirectoryEntry, DirectoryWalkParallelism, FilterEntries, PruneDirectories,
    RootAlias, WalkAncestor, WalkAncestors, SHARED_POOL_BUSY_TIMEOUT,
};
use crate::NormalizedPath;

type Job = Box<dyn FnOnce() + Send + 'static>;

struct PoolState {
    queue: VecDeque<Job>,
    shutdown: bool,
}

struct WorkerPool {
    state: Arc<(Mutex<PoolState>, Condvar)>,
}

impl WorkerPool {
    fn new(threads: usize) -> Arc<Self> {
        let count = if threads == 0 {
            std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get)
        } else {
            threads
        };
        let state = Arc::new((
            Mutex::new(PoolState {
                queue: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        for idx in 0..count {
            let worker_state = Arc::clone(&state);
            let _ = std::thread::Builder::new()
                .name(format!("kernal-walk-{idx}"))
                .spawn(move || worker_loop(&worker_state));
        }
        Arc::new(Self { state })
    }

    fn submit(&self, job: Job) {
        let (lock, cv) = &*self.state;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.queue.push_back(job);
        cv.notify_one();
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        let (lock, cv) = &*self.state;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.shutdown = true;
        cv.notify_all();
    }
}

fn worker_loop(state: &(Mutex<PoolState>, Condvar)) {
    let (lock, cv) = state;
    loop {
        let job = {
            let mut guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while guard.queue.is_empty() && !guard.shutdown {
                guard = cv
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if let Some(job) = guard.queue.pop_front() {
                job
            } else {
                return;
            }
        };
        job();
    }
}

fn shared_pool() -> Arc<WorkerPool> {
    static SHARED: OnceLock<Arc<WorkerPool>> = OnceLock::new();
    Arc::clone(SHARED.get_or_init(|| {
        let threads = crate::env::EnvKey::RayonNumThreads
            .get_string()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(0);
        WorkerPool::new(threads)
    }))
}

#[derive(Clone)]
struct WalkConfig {
    follow: bool,
    include_hidden: bool,
    sorted: bool,
    max_depth: Option<usize>,
    alias: Option<Arc<RootAlias>>,
    prune_directories: Option<PruneDirectories>,
    filter_entries: Option<FilterEntries>,
}

impl WalkConfig {
    fn spell(&self, path: NormalizedPath) -> NormalizedPath {
        match &self.alias {
            Some(alias) => alias.spell(&path),
            None => path,
        }
    }
}

struct DirSlot {
    done: Mutex<Option<Vec<ReadNode>>>,
    cv: Condvar,
}

impl DirSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: Mutex::new(None),
            cv: Condvar::new(),
        })
    }

    fn complete(&self, nodes: Vec<ReadNode>) {
        let mut guard = self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(nodes);
        self.cv.notify_all();
    }

    fn take(&self, timeout: Option<Duration>) -> Result<Vec<ReadNode>, io::Error> {
        let mut guard = self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match timeout {
            None => {
                while guard.is_none() {
                    guard = self
                        .cv
                        .wait(guard)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                Ok(guard.take().unwrap_or_default())
            }
            Some(limit) => {
                let deadline = Instant::now() + limit;
                while guard.is_none() {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::ResourceBusy,
                            "directory walk incomplete: the shared worker pool stayed busy, \
                             so the walk ended before reading the whole tree",
                        ));
                    }
                    let (next_guard, wait_res) = self
                        .cv
                        .wait_timeout(guard, remaining)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard = next_guard;
                    if wait_res.timed_out() && guard.is_none() {
                        return Err(io::Error::new(
                            io::ErrorKind::ResourceBusy,
                            "directory walk incomplete: the shared worker pool stayed busy, \
                             so the walk ended before reading the whole tree",
                        ));
                    }
                }
                Ok(guard.take().unwrap_or_default())
            }
        }
    }
}

enum ReadNode {
    Entry {
        entry: DirectoryEntry,
        children: Option<Arc<DirSlot>>,
    },
    Error(io::Error),
}

fn is_hidden(name: &OsStr) -> bool {
    name.to_str().is_some_and(|s| s.starts_with('.'))
}

fn spawn_read_dir(
    pool: Arc<WorkerPool>,
    config: Arc<WalkConfig>,
    dir_path: NormalizedPath,
    depth: usize,
    ancestors: WalkAncestors,
    slot: Arc<DirSlot>,
) {
    let pool_clone = Arc::clone(&pool);
    pool.submit(Box::new(move || {
        let nodes = read_directory_node(&pool_clone, &config, &dir_path, depth, ancestors);
        slot.complete(nodes);
    }));
}

fn build_child_node(
    pool: &Arc<WorkerPool>,
    config: &Arc<WalkConfig>,
    dir_entry: &fs::DirEntry,
    child_depth: usize,
    can_descend: bool,
    ancestors: &WalkAncestors,
) -> Option<ReadNode> {
    if !config.include_hidden && is_hidden(&dir_entry.file_name()) {
        return None;
    }
    let real_path = NormalizedPath::from_dir_entry(dir_entry);
    let sym_ft = match dir_entry.file_type() {
        Ok(ft) => ft,
        Err(error) => return Some(ReadNode::Error(error)),
    };
    let is_symlink = sym_ft.is_symlink();
    let (is_dir, is_file, is_sym) = if config.follow && is_symlink {
        match fs::metadata(&real_path) {
            Ok(meta) => (meta.is_dir(), meta.is_file(), false),
            Err(error) => return Some(ReadNode::Error(error)),
        }
    } else {
        (sym_ft.is_dir(), sym_ft.is_file(), is_symlink)
    };
    if config.follow && is_dir && is_symlink {
        if let Ok(canonical) = NormalizedPath::canonicalize(&real_path) {
            if let Some(ancestor) = ancestors.find(&canonical) {
                return Some(ReadNode::Error(symbolic_link_cycle(
                    &config.spell(real_path),
                    ancestor,
                )));
            }
        }
    }
    let spelled_path = config.spell(real_path.clone());
    if let Some(keep) = &config.prune_directories {
        if is_dir && !keep(&spelled_path) {
            return None;
        }
    }
    let entry = DirectoryEntry {
        path: spelled_path,
        depth: child_depth,
        is_directory: is_dir,
        is_file,
        is_symbolic_link: is_sym,
        followed_symbolic_links: config.follow,
    };
    if let Some(keep) = &config.filter_entries {
        if !keep(&entry) {
            return None;
        }
    }
    let children = if is_dir && can_descend {
        let child_slot = DirSlot::new();
        spawn_read_dir(
            Arc::clone(pool),
            Arc::clone(config),
            real_path,
            child_depth,
            ancestors.clone(),
            Arc::clone(&child_slot),
        );
        Some(child_slot)
    } else {
        None
    };
    Some(ReadNode::Entry { entry, children })
}

fn read_directory_node(
    pool: &Arc<WorkerPool>,
    config: &Arc<WalkConfig>,
    dir_path: &Path,
    depth: usize,
    mut ancestors: WalkAncestors,
) -> Vec<ReadNode> {
    if config.follow {
        if let Ok(canonical) = NormalizedPath::canonicalize(dir_path) {
            ancestors = WalkAncestors(Some(Arc::new(WalkAncestor {
                canonical,
                parent: ancestors,
            })));
        }
    }
    let read_dir = match fs::read_dir(dir_path) {
        Ok(rd) => rd,
        Err(error) => return vec![ReadNode::Error(error)],
    };
    let mut raw: Vec<io::Result<fs::DirEntry>> = read_dir.collect();
    if config.sorted {
        raw.sort_by(|a, b| match (a, b) {
            (Ok(a), Ok(b)) => a.file_name().cmp(&b.file_name()),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(_), Err(_)) => std::cmp::Ordering::Equal,
        });
    }
    let child_depth = depth + 1;
    let can_descend = config.max_depth.is_none_or(|max| child_depth < max);
    let mut nodes = Vec::with_capacity(raw.len());
    for item in raw {
        match item {
            Ok(dir_entry) => {
                if let Some(node) = build_child_node(
                    pool,
                    config,
                    &dir_entry,
                    child_depth,
                    can_descend,
                    &ancestors,
                ) {
                    nodes.push(node);
                }
            }
            Err(error) => nodes.push(ReadNode::Error(error)),
        }
    }
    nodes
}

struct ParallelWalkIter {
    _pool: Arc<WorkerPool>,
    busy_timeout: Option<Duration>,
    stack: Vec<VecDeque<ReadNode>>,
}

impl Iterator for ParallelWalkIter {
    type Item = io::Result<DirectoryEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let top = self.stack.last_mut()?;
            let Some(node) = top.pop_front() else {
                let _ = self.stack.pop();
                continue;
            };
            match node {
                ReadNode::Error(error) => return Some(Err(error)),
                ReadNode::Entry { entry, children } => {
                    if let Some(slot) = children {
                        match slot.take(self.busy_timeout) {
                            Ok(child_nodes) => {
                                if !child_nodes.is_empty() {
                                    self.stack.push(VecDeque::from(child_nodes));
                                }
                            }
                            Err(error) => {
                                let mut err_queue = VecDeque::new();
                                err_queue.push_back(ReadNode::Error(error));
                                self.stack.push(err_queue);
                            }
                        }
                    }
                    return Some(Ok(entry));
                }
            }
        }
    }
}

pub(super) struct ParallelWalkParams {
    pub(super) root: NormalizedPath,
    pub(super) start: NormalizedPath,
    pub(super) alias: Option<Arc<RootAlias>>,
    pub(super) follow: bool,
    pub(super) include_hidden: bool,
    pub(super) sorted: bool,
    pub(super) max_depth: Option<usize>,
    pub(super) parallelism: DirectoryWalkParallelism,
    pub(super) prune_directories: Option<PruneDirectories>,
    pub(super) filter_entries: Option<FilterEntries>,
}

pub(super) fn run_parallel_walk(
    params: ParallelWalkParams,
) -> Box<dyn Iterator<Item = io::Result<DirectoryEntry>> + Send> {
    let meta_result = if params.follow {
        fs::metadata(&params.start)
    } else {
        fs::symlink_metadata(&params.start)
    };
    let meta = match meta_result {
        Ok(m) => m,
        Err(error) => return Box::new(std::iter::once(Err(error))),
    };
    let is_dir = meta.is_dir();
    let root_entry = DirectoryEntry {
        path: params.root.clone(),
        depth: 0,
        is_directory: is_dir,
        is_file: meta.is_file(),
        is_symbolic_link: meta.file_type().is_symlink(),
        followed_symbolic_links: params.follow || params.alias.is_some(),
    };
    let can_descend = is_dir && params.max_depth.is_none_or(|max| max > 0);
    let (pool, busy_timeout) = match params.parallelism {
        DirectoryWalkParallelism::SharedPool => (shared_pool(), Some(SHARED_POOL_BUSY_TIMEOUT)),
        DirectoryWalkParallelism::DedicatedPool { threads } => (WorkerPool::new(threads), None),
        DirectoryWalkParallelism::Sequential => (WorkerPool::new(1), None),
    };
    let children = if can_descend {
        let config = Arc::new(WalkConfig {
            follow: params.follow,
            include_hidden: params.include_hidden,
            sorted: params.sorted,
            max_depth: params.max_depth,
            alias: params.alias,
            prune_directories: params.prune_directories,
            filter_entries: params.filter_entries,
        });
        let slot = DirSlot::new();
        spawn_read_dir(
            Arc::clone(&pool),
            config,
            params.start,
            0,
            WalkAncestors::default(),
            Arc::clone(&slot),
        );
        Some(slot)
    } else {
        None
    };
    let mut initial = VecDeque::new();
    initial.push_back(ReadNode::Entry {
        entry: root_entry,
        children,
    });
    Box::new(ParallelWalkIter {
        _pool: pool,
        busy_timeout,
        stack: vec![initial],
    })
}
