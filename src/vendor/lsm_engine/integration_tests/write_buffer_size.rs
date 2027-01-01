use crate::lsm_engine::{Database, KeyspaceCreateOptions, KvSeparationOptions};

/// The worker updates the counter just after the flushed table becomes visible.
fn wait_for_empty_write_buffer(db: &Database) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while db.write_buffer_size() != 0 {
        assert!(std::time::Instant::now() < deadline, "still not empty");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn write_buffer_size_after_insert() -> crate::lsm_engine::Result<()> {
    let folder = tempfile::tempdir()?;

    let db = Database::builder(&folder).open()?;

    let tree = db.keyspace("default", KeyspaceCreateOptions::default)?;
    assert_eq!(0, db.write_buffer_size());

    tree.insert("asd", "def")?;

    let write_buffer_size_after = db.write_buffer_size();
    assert!(write_buffer_size_after > 0);

    let mut batch = db.batch();
    batch.insert(&tree, "dsa", "qwe");
    batch.commit()?;

    let write_buffer_size_after_batch = db.write_buffer_size();
    assert!(write_buffer_size_after_batch > write_buffer_size_after);

    tree.rotate_memtable_and_wait()?;
    wait_for_empty_write_buffer(&db);

    Ok(())
}

#[test]
fn write_buffer_size_blob() -> crate::lsm_engine::Result<()> {
    let folder = tempfile::tempdir()?;

    let db = Database::builder(&folder).open()?;

    let tree = db.keyspace("default", || {
        KeyspaceCreateOptions::default().with_kv_separation(Some(KvSeparationOptions::default()))
    })?;
    assert_eq!(0, db.write_buffer_size());

    tree.insert("asd", "def")?;

    let write_buffer_size_after = db.write_buffer_size();
    assert!(write_buffer_size_after > 0);

    let mut batch = db.batch();
    batch.insert(&tree, "dsa", "qwe");
    batch.commit()?;

    let write_buffer_size_after_batch = db.write_buffer_size();
    assert!(write_buffer_size_after_batch > write_buffer_size_after);

    tree.rotate_memtable_and_wait()?;
    wait_for_empty_write_buffer(&db);

    Ok(())
}
