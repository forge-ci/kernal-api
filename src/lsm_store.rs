//! Embedded, ordered key-value storage on a log-structured merge tree.
//!
//! An [`LsmStore`] is one directory owned by one process. It holds named
//! [`Keyspace`]s that share a journal, a block cache and worker threads, and a
//! [`WriteBatch`] commits to several of them atomically.
//!
//! Every call is synchronous and may block: reads on disk, writes on the
//! journal or on a memtable flush that has fallen behind. Keep them off async
//! executor threads. See `docs/lsm-store.md` for durability and format notes.

use crate::lsm_engine;
use std::{fmt, io, ops::RangeBounds, path::Path};

/// Longest accepted key. Keys must also not be empty.
pub const MAX_KEY_BYTES: usize = u16::MAX as usize;
const MAX_VALUE_BYTES: usize = u32::MAX as usize;

/// Resources and journal policy of one store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreOptions {
    /// Capacity of the block cache shared by every keyspace.
    pub cache_bytes: u64,
    /// Threads for flushing and compaction; at least one.
    pub worker_threads: usize,
    /// Largest value a write may carry and recovery will read back. `None`
    /// trusts the lengths found in the journal.
    pub max_journal_value_bytes: Option<usize>,
    /// When set, single writes stay in process memory until
    /// [`LsmStore::persist`] or a batch hands them to the operating system.
    pub manual_journal_persist: bool,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            cache_bytes: 32 * 1024 * 1024,
            worker_threads: 1,
            max_journal_value_bytes: None,
            manual_journal_persist: false,
        }
    }
}

/// Compression of data blocks in table files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compression {
    None,
    #[default]
    Lz4,
}

/// Which index or filter blocks stay in memory outside the block cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlockPinning {
    /// Only those of the most recently written levels.
    #[default]
    RecentLevels,
    /// None, so [`StoreOptions::cache_bytes`] bounds all block memory.
    Never,
    /// All of them.
    Always,
}

/// How a keyspace is created. An existing keyspace keeps the options it was
/// created with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyspaceOptions {
    pub compression: Compression,
    pub index_pinning: BlockPinning,
    pub filter_pinning: BlockPinning,
    /// Size at which the in-memory table is flushed to disk.
    pub max_memtable_bytes: u64,
}

impl Default for KeyspaceOptions {
    fn default() -> Self {
        Self {
            compression: Compression::default(),
            index_pinning: BlockPinning::default(),
            filter_pinning: BlockPinning::default(),
            max_memtable_bytes: 64 * 1024 * 1024,
        }
    }
}

/// How far a write has travelled when the call returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Persist {
    /// Handed to the operating system: survives a process crash only.
    Buffer,
    /// File contents are on disk (`fdatasync`).
    SyncData,
    /// File contents and metadata are on disk (`fsync`).
    SyncAll,
}

/// Facade failure classification; no backend error type crosses this boundary.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("the store is open elsewhere")]
    Locked,
    #[error("the store needs at least one worker thread")]
    NoWorkerThreads,
    #[error("keyspace names are 1 to 255 bytes long")]
    InvalidKeyspaceName,
    #[error("the keyspace was deleted, or its store is closed or a different one")]
    KeyspaceUnavailable,
    #[error("keys are 1 to {MAX_KEY_BYTES} bytes long, not {0}")]
    InvalidKeyLength(usize),
    #[error("a value of {size} bytes exceeds the limit of {limit}")]
    ValueTooLarge { size: usize, limit: usize },
    #[error("the directory holds no store in a supported format")]
    UnsupportedFormat,
    /// An earlier write or sync failed, so later durability cannot be promised.
    #[error("the store stopped accepting writes after a failed sync")]
    Poisoned,
    #[error("the store is damaged: {0}")]
    Corrupt(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn map_error(error: lsm_engine::Error) -> Error {
    use lsm_engine::{Error as Engine, LsmError};
    match error {
        Engine::Io(error) | Engine::Storage(LsmError::Io(error)) => Error::Io(error),
        Engine::Locked => Error::Locked,
        Engine::KeyspaceDeleted => Error::KeyspaceUnavailable,
        Engine::ValueTooLarge { size, limit } => Error::ValueTooLarge { size, limit },
        Engine::InvalidVersion(_) | Engine::Storage(LsmError::InvalidVersion(_)) => {
            Error::UnsupportedFormat
        }
        Engine::Poisoned => Error::Poisoned,
        Engine::Storage(error) => Error::Corrupt(format!("{error:?}")),
        error @ (Engine::JournalRecovery(_)
        | Engine::Decompress(_)
        | Engine::InvalidTrailer
        | Engine::InvalidTag(_)
        | Engine::Unrecoverable) => Error::Corrupt(format!("{error:?}")),
    }
}

fn checked_key(key: &[u8]) -> Result<&[u8], Error> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return Err(Error::InvalidKeyLength(key.len()));
    }
    Ok(key)
}

fn checked_value(value: &[u8]) -> Result<&[u8], Error> {
    if value.len() > MAX_VALUE_BYTES {
        return Err(Error::ValueTooLarge {
            size: value.len(),
            limit: MAX_VALUE_BYTES,
        });
    }
    Ok(value)
}

impl From<Persist> for lsm_engine::PersistMode {
    fn from(persist: Persist) -> Self {
        match persist {
            Persist::Buffer => Self::Buffer,
            Persist::SyncData => Self::SyncData,
            Persist::SyncAll => Self::SyncAll,
        }
    }
}

fn keyspace_options(options: &KeyspaceOptions) -> lsm_engine::KeyspaceCreateOptions {
    use lsm_engine::{
        config::{CompressionPolicy, PinningPolicy},
        CompressionType,
    };
    let mut created = lsm_engine::KeyspaceCreateOptions::default()
        .max_memtable_size(options.max_memtable_bytes)
        .data_block_compression_policy(CompressionPolicy::all(match options.compression {
            Compression::None => CompressionType::None,
            Compression::Lz4 => CompressionType::Lz4,
        }));
    let pinned = |pinning| match pinning {
        BlockPinning::RecentLevels => None,
        BlockPinning::Never => Some(PinningPolicy::all(false)),
        BlockPinning::Always => Some(PinningPolicy::all(true)),
    };
    if let Some(policy) = pinned(options.index_pinning) {
        created = created.index_block_pinning_policy(policy);
    }
    if let Some(policy) = pinned(options.filter_pinning) {
        created = created.filter_block_pinning_policy(policy);
    }
    created
}

/// One open store directory.
///
/// Dropping it stops the workers and syncs the journal. Writes through a
/// [`Keyspace`] then fail with [`Error::KeyspaceUnavailable`], so keep the store
/// for as long as its keyspaces are in use. The directory stays locked until
/// those are dropped as well.
pub struct LsmStore {
    raw: lsm_engine::Database,
}

impl fmt::Debug for LsmStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("LsmStore").finish_non_exhaustive()
    }
}

impl LsmStore {
    /// Opens or creates the store at `directory` with default options.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_with(directory, &StoreOptions::default())
    }

    /// Opens or creates the store at `directory`, replaying its journals.
    pub fn open_with(directory: impl AsRef<Path>, options: &StoreOptions) -> Result<Self, Error> {
        if options.worker_threads == 0 {
            return Err(Error::NoWorkerThreads);
        }
        let raw = lsm_engine::Database::builder(directory)
            .cache_size(options.cache_bytes)
            .worker_threads(options.worker_threads)
            .max_journal_value_bytes(options.max_journal_value_bytes)
            .manual_journal_persist(options.manual_journal_persist)
            .open()
            .map_err(map_error)?;
        Ok(Self { raw })
    }

    /// Opens the keyspace `name`, creating it with `options` if it is new.
    pub fn keyspace(&self, name: &str, options: &KeyspaceOptions) -> Result<Keyspace, Error> {
        if name.is_empty() || name.len() > usize::from(u8::MAX) {
            return Err(Error::InvalidKeyspaceName);
        }
        let raw = self
            .raw
            .keyspace(name, || keyspace_options(options))
            .map_err(map_error)?;
        Ok(Keyspace { raw })
    }

    /// Whether the keyspace `name` exists.
    #[must_use]
    pub fn keyspace_exists(&self, name: &str) -> bool {
        self.raw.keyspace_exists(name)
    }

    /// Starts an atomic batch. With `persist`, its commit persists the journal
    /// that far; without, it follows [`StoreOptions::manual_journal_persist`].
    pub fn batch(&self, persist: Option<Persist>) -> WriteBatch {
        WriteBatch {
            raw: self.raw.batch().durability(persist.map(Into::into)),
        }
    }

    /// Persists every write so far, in all keyspaces.
    pub fn persist(&self, persist: Persist) -> Result<(), Error> {
        self.raw.persist(persist.into()).map_err(map_error)
    }

    /// Configured block-cache capacity.
    #[must_use]
    pub fn cache_capacity_bytes(&self) -> u64 {
        self.raw.cache_capacity()
    }

    /// Block-cache memory in use.
    #[must_use]
    pub fn cache_usage_bytes(&self) -> u64 {
        self.raw.cache_size()
    }

    /// Disk space of all keyspaces and journals.
    pub fn disk_space_bytes(&self) -> Result<u64, Error> {
        self.raw.disk_space().map_err(map_error)
    }

    /// Disk space of the active journal and those waiting for a flush.
    pub fn journal_disk_space_bytes(&self) -> Result<u64, Error> {
        self.raw.journal_disk_space().map_err(map_error)
    }

    /// Number of journal files, the active one included.
    #[must_use]
    pub fn journal_count(&self) -> usize {
        self.raw.journal_count()
    }

    /// Memtable flushes queued or running.
    #[must_use]
    pub fn outstanding_flushes(&self) -> usize {
        self.raw.outstanding_flushes()
    }
}

/// A named, ordered map inside an [`LsmStore`]. Clones share the keyspace.
#[derive(Clone)]
pub struct Keyspace {
    raw: lsm_engine::Keyspace,
}

impl fmt::Debug for Keyspace {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Keyspace").finish_non_exhaustive()
    }
}

impl Keyspace {
    /// The value under `key`.
    pub fn get(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>, Error> {
        let value = self.raw.get(key).map_err(map_error)?;
        Ok(value.map(|value| value.to_vec()))
    }

    /// Sets `key` to `value`.
    pub fn insert(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Result<(), Error> {
        let (key, value) = (checked_key(key.as_ref())?, checked_value(value.as_ref())?);
        self.raw.insert(key, value).map_err(map_error)
    }

    /// Removes `key`; a missing key is not an error.
    pub fn remove(&self, key: impl AsRef<[u8]>) -> Result<(), Error> {
        self.raw
            .remove(checked_key(key.as_ref())?)
            .map_err(map_error)
    }

    /// All entries in key order.
    #[must_use]
    pub fn iter(&self) -> Entries {
        Entries {
            raw: self.raw.iter(),
        }
    }

    /// The entries whose keys start with `prefix`, in key order.
    #[must_use]
    pub fn prefix(&self, prefix: impl AsRef<[u8]>) -> Entries {
        Entries {
            raw: self.raw.prefix(prefix),
        }
    }

    /// The entries whose keys lie in `range`, in key order.
    #[must_use]
    pub fn range<K: AsRef<[u8]>>(&self, range: impl RangeBounds<K>) -> Entries {
        Entries {
            raw: self.raw.range(range),
        }
    }

    /// Queues the in-memory table for flushing to disk. Returns whether there
    /// was anything in it. Watch [`LsmStore::outstanding_flushes`] and
    /// [`Self::sealed_memtable_count`] for completion.
    pub fn rotate_memtable(&self) -> Result<bool, Error> {
        self.raw.rotate_memtable().map_err(map_error)
    }

    /// In-memory tables waiting for their flush.
    #[must_use]
    pub fn sealed_memtable_count(&self) -> usize {
        self.raw.sealed_memtable_count()
    }

    /// Disk space of this keyspace's table files, journals excluded.
    #[must_use]
    pub fn disk_space_bytes(&self) -> u64 {
        self.raw.disk_space()
    }
}

/// One stored key and its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
}

/// Iterator over a keyspace as it was when the iterator was created.
pub struct Entries {
    raw: lsm_engine::Iter,
}

impl fmt::Debug for Entries {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Entries").finish_non_exhaustive()
    }
}

fn entry(guard: lsm_engine::Guard) -> Result<Entry, Error> {
    let (key, value) = guard.into_inner().map_err(map_error)?;
    Ok(Entry {
        key: key.to_vec(),
        value: value.to_vec(),
    })
}

impl Iterator for Entries {
    type Item = Result<Entry, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        self.raw.next().map(entry)
    }
}

impl DoubleEndedIterator for Entries {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.raw.next_back().map(entry)
    }
}

/// Writes to one or more keyspaces that are applied together by
/// [`Self::commit`]. Dropping the batch discards it.
#[must_use = "a batch does nothing until it is committed"]
pub struct WriteBatch {
    raw: lsm_engine::OwnedWriteBatch,
}

impl fmt::Debug for WriteBatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WriteBatch")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl WriteBatch {
    /// Adds an insert. Later writes to the same key win.
    pub fn insert(
        &mut self,
        keyspace: &Keyspace,
        key: impl AsRef<[u8]>,
        value: impl AsRef<[u8]>,
    ) -> Result<(), Error> {
        let (key, value) = (checked_key(key.as_ref())?, checked_value(value.as_ref())?);
        self.raw.insert(&keyspace.raw, key, value);
        Ok(())
    }

    /// Adds a removal.
    pub fn remove(&mut self, keyspace: &Keyspace, key: impl AsRef<[u8]>) -> Result<(), Error> {
        self.raw.remove(&keyspace.raw, checked_key(key.as_ref())?);
        Ok(())
    }

    /// Number of writes added.
    #[must_use]
    pub fn len(&self) -> usize {
        self.raw.len()
    }

    /// Whether no write was added.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    /// Applies every write, or none of them.
    pub fn commit(self) -> Result<(), Error> {
        self.raw.commit().map_err(map_error)
    }
}
