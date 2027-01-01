//! Opens a store that the vendored engine's origin wrote, so a change of the
//! on-disk format fails here. See `tests/fixtures/lsm-store-v3/README.md`.
#![cfg(feature = "lsm-store")]

use kernal_api::lsm_store::{KeyspaceOptions, LsmStore, Persist};
use std::collections::BTreeMap;
use std::path::Path;

const KEYSPACES: [&str; 3] = ["repo_0011223344556677", "portable_deps", "defaults"];
const JOURNAL: &str = "0.jnl";
const JOURNAL_BYTES: u64 = 64 * 1024 * 1024;
const FILES: &[(&str, &[u8])] = &[
    ("0.jnl", include_bytes!("../fixtures/lsm-store-v3/0.jnl")),
    (
        "keyspaces/0/current",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/0/current"),
    ),
    (
        "keyspaces/0/tables/3",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/0/tables/3"),
    ),
    (
        "keyspaces/0/v0",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/0/v0"),
    ),
    (
        "keyspaces/0/v1",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/0/v1"),
    ),
    (
        "keyspaces/0/v2",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/0/v2"),
    ),
    (
        "keyspaces/0/v3",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/0/v3"),
    ),
    (
        "keyspaces/0/v4",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/0/v4"),
    ),
    (
        "keyspaces/0/v5",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/0/v5"),
    ),
    (
        "keyspaces/1/current",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/1/current"),
    ),
    (
        "keyspaces/1/tables/0",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/1/tables/0"),
    ),
    (
        "keyspaces/1/v2",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/1/v2"),
    ),
    (
        "keyspaces/2/current",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/2/current"),
    ),
    (
        "keyspaces/2/tables/0",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/2/tables/0"),
    ),
    (
        "keyspaces/2/v1",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/2/v1"),
    ),
    (
        "keyspaces/2/v2",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/2/v2"),
    ),
    (
        "keyspaces/3/current",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/3/current"),
    ),
    (
        "keyspaces/3/tables/0",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/3/tables/0"),
    ),
    (
        "keyspaces/3/v0",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/3/v0"),
    ),
    (
        "keyspaces/3/v1",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/3/v1"),
    ),
    (
        "keyspaces/3/v2",
        include_bytes!("../fixtures/lsm-store-v3/keyspaces/3/v2"),
    ),
    (
        "version",
        include_bytes!("../fixtures/lsm-store-v3/version"),
    ),
];

type Contents = BTreeMap<(String, Vec<u8>), Vec<u8>>;

fn restore(dir: &Path) {
    for (name, bytes) in FILES {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    std::fs::write(dir.join("lock"), []).unwrap();
    let journal = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.join(JOURNAL));
    journal.unwrap().set_len(JOURNAL_BYTES).unwrap();
}

/// Bytes that LZ4 cannot shrink.
fn noise(seed: u32, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2_654_435_761) | 1;
    let next = |_| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state >> 24) as u8
    };
    (0..len).map(next).collect()
}

/// One write: keyspace, key, and the value or a removal.
type Write = (&'static str, Vec<u8>, Option<Vec<u8>>);

/// The first batch of the writing program, which it flushed to table files.
fn flushed() -> Vec<Write> {
    let row = |index: u32| {
        let value = format!("value {index} ").repeat(4);
        KEYSPACES.map(|name| {
            (
                name,
                format!("dg:{index:04}").into(),
                Some(value.clone().into()),
            )
        })
    };
    (0..200).flat_map(row).collect()
}

/// Its second batch, which exists only in the journal.
fn journalled() -> Vec<Write> {
    let [repo, portable, _] = KEYSPACES;
    let mut writes: Vec<Write> = Vec::new();
    for index in 0..20 {
        writes.push((
            repo,
            format!("idx:{index:04}").into(),
            Some(noise(index, 40)),
        ));
    }
    for index in 0..10 {
        let key = format!("dg:{index:04}").into_bytes();
        writes.push((repo, key.clone(), None));
        writes.push((portable, key, Some(b"replaced".to_vec())));
    }
    writes.push((portable, b"compressible".to_vec(), Some(vec![b'z'; 9_000])));
    writes.push((portable, b"incompressible".to_vec(), Some(noise(7, 5_000))));
    writes
}

fn expected() -> Contents {
    let mut contents = Contents::new();
    for (name, key, value) in flushed().into_iter().chain(journalled()) {
        match value {
            Some(value) => contents.insert((name.into(), key), value),
            None => contents.remove(&(name.into(), key)),
        };
    }
    contents
}

fn commit(store: &LsmStore, writes: Vec<Write>) {
    let mut batch = store.batch(Some(Persist::Buffer));
    for (name, key, value) in writes {
        let keyspace = store.keyspace(name, &KeyspaceOptions::default()).unwrap();
        match value {
            Some(value) => batch.insert(&keyspace, key, value).unwrap(),
            None => batch.remove(&keyspace, key).unwrap(),
        }
    }
    batch.commit().unwrap();
}

/// Zeroes the sequence number in the start record of each batch. Background
/// flushes take numbers from the same counter, so their timing decides it.
fn without_sequence_numbers(journal: &[u8]) -> Vec<u8> {
    let mut journal = journal.to_vec();
    for writes in [flushed().len(), journalled().len()] {
        // Record tag and item count, then the eight-byte sequence number.
        let mut start = vec![1];
        start.extend(u32::try_from(writes).unwrap().to_le_bytes());
        let mut found = (0..journal.len()).filter(|at| journal[*at..].starts_with(&start));
        let at = found.next().expect("a batch start");
        assert_eq!(found.next(), None, "ambiguous batch start");
        journal[at + start.len()..][..8].fill(0);
    }
    journal
}

fn read_all(store: &LsmStore) -> Contents {
    let mut contents = Contents::new();
    for name in KEYSPACES {
        assert!(store.keyspace_exists(name), "{name} is missing");
        let keyspace = store.keyspace(name, &KeyspaceOptions::default()).unwrap();
        for entry in keyspace.iter() {
            let entry = entry.unwrap();
            contents.insert((name.into(), entry.key), entry.value);
        }
    }
    contents
}

#[test]
fn a_store_written_by_the_origin_opens_and_stays_usable() {
    let dir = tempfile::tempdir().unwrap();
    restore(dir.path());
    {
        let store = LsmStore::open(dir.path()).unwrap();
        assert!(read_all(&store) == expected(), "contents differ");
        let keyspace = store
            .keyspace(KEYSPACES[0], &KeyspaceOptions::default())
            .unwrap();
        keyspace.insert("new", "x").unwrap();
    }
    let store = LsmStore::open(dir.path()).unwrap();
    let mut contents = expected();
    contents.insert((KEYSPACES[0].into(), b"new".to_vec()), b"x".to_vec());
    assert!(
        read_all(&store) == contents,
        "contents differ after a write"
    );
}

/// The reverse direction: the same writes leave the journal that the origin
/// left, so it can read ours. Table files carry timestamps and cannot be
/// compared this way.
#[test]
fn the_same_writes_leave_the_origin_journal() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = LsmStore::open(dir.path()).unwrap();
        commit(&store, flushed());
        commit(&store, journalled());
        store.persist(Persist::SyncAll).unwrap();
    }
    let origin = |name| FILES.iter().find(|(file, _)| *file == name).unwrap().1;
    let ours = |name| std::fs::read(dir.path().join(name)).unwrap();
    assert_eq!(ours("version"), origin("version"));
    let (ours, origin) = (ours(JOURNAL), origin(JOURNAL));
    let (written, padding) = ours.split_at(origin.len());
    let same = without_sequence_numbers(written) == without_sequence_numbers(origin);
    assert!(same, "the journals differ");
    assert!(padding.iter().all(|byte| *byte == 0), "ours has more data");
}
