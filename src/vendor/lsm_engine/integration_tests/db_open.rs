use crate::lsm_engine::Database;

#[test]
fn db_open() -> crate::lsm_engine::Result<()> {
    let folder = tempfile::tempdir()?;

    {
        let _db = Database::builder(&folder).open()?;
    }

    // DB should not be locked
    {
        let _db = Database::builder(&folder).open()?;
    }

    Ok(())
}

#[test]
fn db_open_with_keyspace() -> crate::lsm_engine::Result<()> {
    let folder = tempfile::tempdir()?;

    {
        let db = Database::builder(&folder).open()?;
        let _keyspace = db.keyspace("hello", Default::default)?;
    }

    // DB should not be locked
    {
        let _db = Database::builder(&folder).open()?;
    }

    Ok(())
}
