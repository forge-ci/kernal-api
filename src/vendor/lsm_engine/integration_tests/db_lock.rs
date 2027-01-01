use crate::lsm_engine::{Database, KeyspaceCreateOptions};

#[test]
fn db_lock() -> crate::lsm_engine::Result<()> {
    let folder = tempfile::tempdir()?;

    let db = Database::builder(&folder).open()?;
    let tree = db.keyspace("default", KeyspaceCreateOptions::default)?;

    tree.insert("asd", "def")?;
    tree.insert("efg", "hgf")?;
    tree.insert("hij", "wer")?;

    drop(db);

    assert!(matches!(
        Database::builder(&folder).open(),
        Err(crate::lsm_engine::Error::Locked),
    ));

    Ok(())
}
