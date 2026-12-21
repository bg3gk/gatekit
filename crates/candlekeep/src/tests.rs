use super::*;

#[test]
fn catalog_requires_complete_tables_and_keys() -> Result<()> {
    for ddl in [
        CATALOG.replace("1129204555", "99"),
        CATALOG.replace("digest TEXT NOT NULL UNIQUE", "digest TEXT NOT NULL"),
        CATALOG.replace(
            "PRIMARY KEY(symbol, image, rva)",
            "PRIMARY KEY(symbol, image)",
        ),
        CATALOG.replace(" REFERENCES revision", ""),
        CATALOG.replace(") STRICT;", ");"),
        CATALOG.replace("author TEXT NOT NULL", "author BLOB NOT NULL"),
        CATALOG.replace("evidence TEXT NOT NULL", "evidence TEXT"),
    ] {
        let db = Connection::open_in_memory()?;
        db.execute_batch(&ddl)?;
        assert!(Store::initialize(db).is_err(), "{ddl}");
    }
    Ok(())
}

#[test]
fn opening_a_partial_catalog_never_repairs_or_writes_it() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("candlekeep-partial-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("catalog.sqlite");
    let db = Connection::open(&path)?;
    db.execute_batch(CATALOG)?;
    db.execute_batch(
        "INSERT INTO revision(kind,author) VALUES ('image','fixture');
                      PRAGMA user_version=42",
    )?;
    drop(db);
    let before = std::fs::read(&path)?;
    let mut export = Vec::new();
    Store::open_read_only(&path)?.export_portable(&mut export)?;
    assert_eq!(std::fs::read(&path)?, before);
    for mutation in [
        "DROP TABLE finding",
        "CREATE VIEW finding AS SELECT revision FROM revision",
    ] {
        Connection::open(&path)?.execute_batch(mutation)?;
        let before = std::fs::read(&path)?;
        assert!(Store::open_read_only(&path).is_err());
        assert!(Store::open(&path).is_err());
        assert_eq!(std::fs::read(&path)?, before);
    }
    std::fs::remove_file(path)?;
    std::fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn wal_conversion_releases_its_read_lock_before_retrying_a_reserved_writer() -> Result<()> {
    let exe = std::env::current_exe()?;
    let root = exe.parent().unwrap();
    let path = root.join(format!("candlekeep-wal-{}.sqlite", std::process::id()));
    std::fs::File::create_new(&path)?;
    {
        let first = Connection::open(&path)?;
        first.busy_timeout(TIMEOUT)?;
        first.execute_batch(CATALOG)?;
        let mut second = Connection::open(&path)?;
        second.busy_timeout(Duration::ZERO)?;
        let writer = second.transaction_with_behavior(TransactionBehavior::Immediate)?;
        writer.execute(
            "INSERT INTO revision(kind,author) VALUES ('note','concurrent writer')",
            [],
        )?;
        // This is the exact interleaving between schema commit and WAL setup.
        // The second connection can commit only once the first releases SHARED.
        let mut writer = Some(writer);
        enable_wal(&first, |_| writer.take().unwrap().commit().unwrap())?;
        assert!(writer.is_none());
        check_schema(&first, CATALOG, "catalog")?;
        let observer = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mode: String = observer.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        assert_eq!(mode, "wal");
        let author: String =
            observer.query_row("SELECT author FROM revision", [], |row| row.get(0))?;
        assert_eq!(author, "concurrent writer");
    }
    std::fs::remove_file(path)?;
    Ok(())
}
