# LSM store

Enable the `lsm-store` feature for `kernal_api::lsm_store`, an embedded, ordered
key-value store on a log-structured merge tree. Writes are appended to a journal
and an in-memory table, and worker threads turn full tables into sorted,
compressed files. That makes small frequent writes cheap.

```rust
use kernal_api::lsm_store::{KeyspaceOptions, LsmStore, Persist};

let store = LsmStore::open("cache/metadata")?;
let items = store.keyspace("items", &KeyspaceOptions::default())?;
let mut batch = store.batch(Some(Persist::Buffer));
batch.insert(&items, "key", "value")?;
batch.commit()?;
store.persist(Persist::SyncAll)?;
```

The facade owns the mechanics. The application owns keyspace names, memory
budgets, and when to sync. All calls block, so make them on a blocking worker.

## Ownership

One process owns a store directory; a second opener gets `Error::Locked`.
Keep the `LsmStore` while its keyspaces are in use: once it is dropped, writes
through them fail with `Error::KeyspaceUnavailable`. The directory stays locked
until the keyspaces are dropped too.

## Durability

`Persist::Buffer` survives a process crash. `SyncData` and `SyncAll` also survive
a power cut. With `StoreOptions::manual_journal_persist`, a single write stays in
process memory until the next `persist` or batch with a persist mode.

After a crash, opening replays the journals and drops an incomplete last batch.
After a failed write or sync the store returns `Error::Poisoned` for every later
write, because it can no longer say what is on disk. Reopen it.

## Memory and disk

- `cache_bytes` bounds block memory only if the keyspaces use
  `BlockPinning::Never`; pinned blocks are held outside the cache.
- `max_journal_value_bytes` refuses larger writes and bounds what recovery
  allocates for a damaged journal. Lowering it below a value that is still in a
  journal makes the store fail to open.
- Each journal is created at 64 MiB, sparse where the file system allows it.
- `rotate_memtable` queues a flush. `outstanding_flushes` and
  `sealed_memtable_count` show when it is done.
- A keyspace keeps the options it was created with.

## Format

The format is stable: `tests/data/lsm_store_format.rs` opens a checked-in store
and compares a new journal with it. Stores in older formats are refused with
`Error::UnsupportedFormat`.

The engine is vendored source under the MIT or Apache-2.0 licence; see
`src/vendor/lsm_engine/README.md` for its origin and how to update it.

The engine is part of this crate, so a consumer that wants it optimized in
development builds sets `opt-level` for the `kernal-api` package.
