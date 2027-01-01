#![cfg(feature = "lsm-store")]

use kernal_api::lsm_store::{
    BlockPinning, Compression, Entry, Error, Keyspace, KeyspaceOptions, LsmStore, Persist,
    StoreOptions, MAX_KEY_BYTES,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The settings a cache daemon uses: bounded memory and explicit syncs.
fn bounded() -> StoreOptions {
    StoreOptions {
        cache_bytes: 8 * 1024 * 1024,
        worker_threads: 1,
        max_journal_value_bytes: Some(1024 * 1024),
        manual_journal_persist: true,
    }
}

fn unpinned() -> KeyspaceOptions {
    KeyspaceOptions {
        compression: Compression::Lz4,
        index_pinning: BlockPinning::Never,
        filter_pinning: BlockPinning::Never,
        ..KeyspaceOptions::default()
    }
}

fn open(dir: &Path) -> LsmStore {
    LsmStore::open_with(dir, &bounded()).expect("open store")
}

fn wait_for_flushes(store: &LsmStore, keyspace: &Keyspace) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while store.outstanding_flushes() > 0 || keyspace.sealed_memtable_count() > 0 {
        assert!(Instant::now() < deadline, "memtable flush did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn active_journal(dir: &Path) -> PathBuf {
    let id =
        |path: &PathBuf| -> u64 { path.file_stem().unwrap().to_str().unwrap().parse().unwrap() };
    std::fs::read_dir(dir)
        .expect("read store")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "jnl"))
        .max_by_key(id)
        .expect("an active journal")
}

#[test]
fn values_survive_a_reopen_and_keyspaces_are_isolated() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = open(dir.path());
        assert!(!store.keyspace_exists("left"));
        let left = store.keyspace("left", &unpinned()).unwrap();
        let right = store.keyspace("right", &unpinned()).unwrap();
        assert!(store.keyspace_exists("left"));
        left.insert("key", "one").unwrap();
        left.insert("key", "two").unwrap();
        left.insert("gone", "x").unwrap();
        left.remove("gone").unwrap();
        right.insert("key", "other").unwrap();
        store.persist(Persist::SyncAll).unwrap();
    }
    let store = open(dir.path());
    let left = store.keyspace("left", &unpinned()).unwrap();
    let right = store.keyspace("right", &unpinned()).unwrap();
    assert_eq!(left.get("key").unwrap().as_deref(), Some(&b"two"[..]));
    assert_eq!(left.get("gone").unwrap(), None);
    assert_eq!(right.get("key").unwrap().as_deref(), Some(&b"other"[..]));
}

#[test]
fn a_batch_spans_keyspaces_and_applies_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let index = store.keyspace("index", &unpinned()).unwrap();
    let data = store.keyspace("data", &unpinned()).unwrap();
    data.insert("stale", "x").unwrap();

    let mut batch = store.batch(Some(Persist::Buffer));
    assert!(batch.is_empty());
    batch.insert(&index, "a", "1").unwrap();
    batch.insert(&data, "a", "first").unwrap();
    batch.insert(&data, "a", "second").unwrap();
    batch.remove(&data, "stale").unwrap();
    assert_eq!(batch.len(), 4);
    assert_eq!(
        index.get("a").unwrap(),
        None,
        "nothing applies before commit"
    );
    batch.commit().unwrap();

    assert_eq!(index.get("a").unwrap().as_deref(), Some(&b"1"[..]));
    assert_eq!(data.get("a").unwrap().as_deref(), Some(&b"second"[..]));
    assert_eq!(data.get("stale").unwrap(), None);
}

#[test]
fn iteration_is_ordered_bounded_and_reversible() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let keyspace = store.keyspace("items", &unpinned()).unwrap();
    for key in ["dg:2", "idx:1", "dg:1", "zz"] {
        keyspace.insert(key, key.to_uppercase()).unwrap();
    }
    let keys = |entries: Result<Vec<Entry>, Error>| -> Vec<String> {
        let entries = entries.unwrap();
        entries
            .into_iter()
            .map(|entry| String::from_utf8(entry.key).unwrap())
            .collect()
    };
    assert_eq!(
        keys(keyspace.iter().collect()),
        ["dg:1", "dg:2", "idx:1", "zz"]
    );
    assert_eq!(keys(keyspace.prefix("dg:").collect()), ["dg:1", "dg:2"]);
    assert_eq!(
        keys(keyspace.prefix("dg:").rev().collect()),
        ["dg:2", "dg:1"]
    );
    assert_eq!(
        keys(keyspace.range("dg:2"..="idx:1").collect()),
        ["dg:2", "idx:1"]
    );

    // An iterator reads the state at its creation.
    let before = keyspace.iter();
    keyspace.insert("aa", "late").unwrap();
    assert_eq!(before.count(), 4);
    assert_eq!(keyspace.iter().next().unwrap().unwrap().value, b"late");
}

#[test]
fn statistics_follow_rotation_and_flush() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    assert_eq!(store.cache_capacity_bytes(), 8 * 1024 * 1024);
    let keyspace = store.keyspace("items", &unpinned()).unwrap();
    assert!(
        !keyspace.rotate_memtable().unwrap(),
        "an empty memtable stays"
    );
    for index in 0..2_000_u32 {
        keyspace.insert(index.to_be_bytes(), vec![7; 256]).unwrap();
    }
    assert_eq!(keyspace.disk_space_bytes(), 0);
    assert!(keyspace.rotate_memtable().unwrap());
    wait_for_flushes(&store, &keyspace);

    let on_disk = keyspace.disk_space_bytes();
    assert!(on_disk > 0);
    assert!(
        on_disk < 2_000 * 256 / 4,
        "LZ4 must compress {on_disk} bytes"
    );
    assert!(store.disk_space_bytes().unwrap() >= on_disk);
    assert!(store.journal_disk_space_bytes().unwrap() > 0);
    assert!(store.journal_count() >= 1);
    assert!(keyspace.get(7_u32.to_be_bytes()).unwrap().is_some());
    assert!(
        store.cache_usage_bytes() > 0,
        "the read went through the cache"
    );
    assert!(store.cache_usage_bytes() <= store.cache_capacity_bytes());
}

#[test]
fn oversized_values_are_refused_without_damage() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let keyspace = store.keyspace("items", &unpinned()).unwrap();
    let limit = 1024 * 1024;
    keyspace.insert("fits", vec![1; limit]).unwrap();
    let refused = |error| matches!(error, Error::ValueTooLarge { size, limit: max } if size == limit + 1 && max == limit);
    assert!(refused(
        keyspace.insert("big", vec![1; limit + 1]).unwrap_err()
    ));

    let mut batch = store.batch(None);
    batch.insert(&keyspace, "small", "x").unwrap();
    batch.insert(&keyspace, "big", vec![1; limit + 1]).unwrap();
    assert!(refused(batch.commit().unwrap_err()));
    assert_eq!(
        keyspace.get("small").unwrap(),
        None,
        "a refused batch is not half applied"
    );
    keyspace.insert("small", "x").unwrap();
}

/// The limit also guards recovery, so it must not drop below stored values.
#[test]
fn a_journal_value_above_a_lowered_limit_fails_the_open() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = open(dir.path());
        let keyspace = store.keyspace("items", &unpinned()).unwrap();
        keyspace.insert("key", vec![1; 2_000]).unwrap();
    }
    let lowered = StoreOptions {
        max_journal_value_bytes: Some(1_000),
        ..bounded()
    };
    let error = LsmStore::open_with(dir.path(), &lowered).unwrap_err();
    assert!(matches!(error, Error::ValueTooLarge { .. }), "{error:?}");
    let store = open(dir.path());
    let keyspace = store.keyspace("items", &unpinned()).unwrap();
    assert!(keyspace.get("key").unwrap().is_some(), "nothing was lost");
}

#[test]
fn invalid_input_is_an_error_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let no_workers = StoreOptions {
        worker_threads: 0,
        ..bounded()
    };
    assert!(matches!(
        LsmStore::open_with(dir.path(), &no_workers),
        Err(Error::NoWorkerThreads)
    ));

    let store = open(dir.path());
    for name in [String::new(), "n".repeat(256)] {
        assert!(matches!(
            store.keyspace(&name, &unpinned()),
            Err(Error::InvalidKeyspaceName)
        ));
    }
    let keyspace = store.keyspace("items", &unpinned()).unwrap();
    let longest = vec![b'k'; MAX_KEY_BYTES];
    keyspace.insert(&longest, "x").unwrap();
    assert!(keyspace.get(&longest).unwrap().is_some());
    let mut batch = store.batch(None);
    for key in [Vec::new(), vec![b'k'; MAX_KEY_BYTES + 1]] {
        assert!(matches!(
            keyspace.insert(&key, "x"),
            Err(Error::InvalidKeyLength(_))
        ));
        assert!(matches!(
            keyspace.remove(&key),
            Err(Error::InvalidKeyLength(_))
        ));
        assert!(matches!(
            batch.insert(&keyspace, &key, "x"),
            Err(Error::InvalidKeyLength(_))
        ));
        assert!(matches!(
            batch.remove(&keyspace, &key),
            Err(Error::InvalidKeyLength(_))
        ));
    }
}

#[test]
fn a_second_opener_is_told_the_store_is_locked() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    assert!(matches!(LsmStore::open(dir.path()), Err(Error::Locked)));
    let keyspace = store.keyspace("items", &unpinned()).unwrap();
    drop(store);
    assert!(matches!(
        keyspace.insert("key", "x"),
        Err(Error::KeyspaceUnavailable)
    ));
    assert!(matches!(LsmStore::open(dir.path()), Err(Error::Locked)));
    drop(keyspace);
    LsmStore::open(dir.path()).expect("the lock is released on drop");
}

#[test]
fn a_directory_in_another_format_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    drop(open(dir.path()));
    std::fs::write(dir.path().join("version"), [b'F', b'J', b'L', 2]).unwrap();
    let error = LsmStore::open(dir.path()).unwrap_err();
    assert!(matches!(error, Error::UnsupportedFormat), "{error:?}");
}

/// A power cut can leave the journal ending in the middle of a record.
#[test]
fn a_torn_journal_tail_drops_only_the_torn_record() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = open(dir.path());
        let keyspace = store.keyspace("items", &unpinned()).unwrap();
        keyspace.insert("kept", "x").unwrap();
        keyspace.insert("torn", "y".repeat(2_000)).unwrap();
        store.persist(Persist::Buffer).unwrap();
    }
    let journal = active_journal(dir.path());
    let mut bytes = std::fs::read(&journal).unwrap();
    let written = bytes.iter().rposition(|byte| *byte != 0).unwrap() + 1;
    bytes[written - 1_000..written].fill(0);
    std::fs::write(&journal, &bytes).unwrap();

    let store = open(dir.path());
    let keyspace = store.keyspace("items", &unpinned()).unwrap();
    assert_eq!(keyspace.get("kept").unwrap().as_deref(), Some(&b"x"[..]));
    assert_eq!(keyspace.get("torn").unwrap(), None);
    keyspace.insert("after", "writable").unwrap();
}

/// No caller syncs or rotates here, so the store must bound its own journals.
#[test]
fn journals_are_reclaimed_under_sustained_writes() {
    const VALUE: usize = 256 * 1024;
    const TOTAL: usize = 160 * 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let keyspace = store.keyspace("items", &unpinned()).unwrap();
    let value = vec![0x5A; VALUE];
    for index in 0..TOTAL / VALUE {
        let mut batch = store.batch(Some(Persist::Buffer));
        batch
            .insert(&keyspace, index.to_be_bytes(), &value)
            .unwrap();
        batch.commit().unwrap();
    }
    wait_for_flushes(&store, &keyspace);
    let journals = store.journal_disk_space_bytes().unwrap();
    assert!(
        journals < TOTAL as u64 / 2,
        "{journals} bytes of journals remain"
    );
}
