use super::*;

#[test]
fn wal_conversion_releases_its_read_lock_before_retrying_a_reserved_writer() -> Result<()> {
    let exe = std::env::current_exe()?;
    let root = exe.parent().unwrap();
    let path = root.join(format!("candlekeep-wal-{}.sqlite", std::process::id()));
    std::fs::File::create_new(&path)?;
    {
        let first = Connection::open(&path)?;
        first.busy_timeout(TIMEOUT)?;
        first.execute_batch(include_str!("schema.sql"))?;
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
        check_schema(&first)?;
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
