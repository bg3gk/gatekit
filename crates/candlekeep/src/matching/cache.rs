//! Only reproducible function fingerprints live here. Catalog connections
//! never attach this file, including when a reader opens an older catalog.
use super::{ALGORITHM, Image, IndexReport, PeFile, Result, Row, Store, scan};
use crate::{TIMEOUT, error};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

pub(super) const LIMIT: u64 = 1024 * 1024 * 1024;
const APPLICATION_ID: i64 = 1129007448;

fn path(store: &Store) -> Result<PathBuf> {
    let base = store
        .0
        .path()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error("indexing requires a file-backed catalog"))?;
    Ok(Path::new(base).with_added_extension("indexes.sqlite"))
}

fn check(db: &Connection) -> Result<()> {
    let (id, version): (i64, i64) = db.query_row(
        "SELECT application_id,user_version FROM pragma_application_id,pragma_user_version",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if id != APPLICATION_ID || version != 1 {
        return Err(error("expected a Candlekeep function index v1"));
    }
    Ok(())
}

pub(super) fn reader(store: &Store) -> Result<Connection> {
    let path = path(store)?;
    if !path.try_exists()? {
        return Err(error(
            "function index unavailable, select the local images first",
        ));
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(TIMEOUT)?;
    db.pragma_update(None, "temp_store", "MEMORY")?;
    check(&db)?;
    Ok(db)
}

fn writer(store: &Store, budget: u64) -> Result<Connection> {
    let mut db = Connection::open_with_flags(
        path(store)?,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(TIMEOUT)?;
    db.pragma_update(None, "temp_store", "MEMORY")?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))? == 0
        && !tx.prepare("SELECT 1 FROM sqlite_schema")?.exists([])?
    {
        tx.execute_batch(include_str!("index.sql"))?;
    }
    check(&tx)?;
    tx.commit()?;
    let page: u32 = db.pragma_query_value(None, "page_size", |r| r.get(0))?;
    let max = u32::try_from(budget / u64::from(page))?;
    let actual: u32 = db.pragma_update_and_check(None, "max_page_count", max, |r| r.get(0))?;
    if actual > max {
        return Err(error("existing function index exceeds the cache budget"));
    }
    Ok(db)
}

fn complete(db: &Connection, sha: &str) -> rusqlite::Result<Option<(usize, usize)>> {
    db.query_row(
        "SELECT indexed,skipped FROM index_status WHERE image=?1 AND algorithm=?2
         AND indexed=(SELECT count(*) FROM function_index WHERE image=?1)",
        params![sha, ALGORITHM],
        |r| Ok((r.get::<_, u32>(0)? as usize, r.get::<_, u32>(1)? as usize)),
    )
    .optional()
}

pub(super) fn require(db: &Connection, sha: &str) -> Result<()> {
    if complete(db, sha)?.is_none() {
        return Err(error(format!(
            "function index unavailable for {sha}, select that exact image"
        )));
    }
    Ok(())
}

pub(super) fn index(
    store: &Store,
    path: &Path,
    mut pe: PeFile,
    image: Image,
    budget: u64,
) -> Result<IndexReport> {
    let source = path.canonicalize()?;
    let source = source
        .to_str()
        .ok_or_else(|| error("index source must have a Unicode path"))?;
    let mut db = writer(store, budget)?;
    // Decode outside the writer transaction. Another process may publish
    // the same key during this scan, so check for it again at publication.
    let mut scanned = None;
    let mut evicted = Vec::new();
    let mut originals = Vec::new();
    let (indexed, skipped, reused) = loop {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((indexed, skipped)) = complete(&tx, &image.sha256)? {
            tx.execute(
                "UPDATE index_status SET source=?2,product=?3,build=?4,variant=?5
                 WHERE image=?1 AND (source!=?2 OR product!=?3 OR build!=?4 OR variant!=?5)",
                params![
                    image.sha256,
                    source,
                    image.product,
                    image.build,
                    image.variant
                ],
            )?;
            tx.commit()?;
            evicted.clear();
            break (indexed, skipped, true);
        }
        let Some((rows, skipped)) = &scanned else {
            drop(tx);
            scanned = Some(scan(&mut pe)?);
            continue;
        };
        match publish(&tx, &image, source, rows, *skipped, &evicted) {
            Ok(()) => {
                tx.commit()?;
                break (rows.len(), *skipped, false);
            }
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::DiskFull) => {
                // SQLITE_FULL can roll back the entire transaction. Reclaim
                // one more verified entry in the next atomic publication.
                drop(tx);
                let (sha, original) = victim(&db, &image.sha256, &evicted)?.ok_or_else(|| {
                    error("function index full, no reproducible entry can be evicted")
                })?;
                evicted.push(sha);
                originals.push(original);
            }
            Err(e) => return Err(e.into()),
        }
    };
    let cache_bytes = db.query_row(
        "SELECT page_size*page_count FROM pragma_page_size,pragma_page_count",
        [],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(IndexReport {
        image,
        algorithm: ALGORITHM,
        indexed,
        skipped,
        reused,
        cache_bytes: u64::try_from(cache_bytes)?,
        evicted,
    })
}

fn publish(
    db: &Connection,
    image: &Image,
    source: &str,
    rows: &[Row],
    skipped: usize,
    evicted: &[String],
) -> rusqlite::Result<()> {
    for sha in evicted {
        db.execute(
            "DELETE FROM index_status WHERE image=?1 AND algorithm=?2",
            params![sha, ALGORITHM],
        )?;
    }
    db.execute("DELETE FROM index_status WHERE image=?1", [&image.sha256])?;
    db.execute(
        "INSERT INTO index_status VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            image.sha256,
            ALGORITHM,
            image.product,
            image.build,
            image.variant,
            source,
            rows.len() as i64,
            skipped as i64
        ],
    )?;
    let mut insert = db.prepare("INSERT INTO function_index VALUES(?1,?2,?3,?4,?5,?6,?7)")?;
    for row in rows {
        insert.execute(params![
            image.sha256,
            row.rva,
            row.length,
            row.instructions,
            row.body.as_slice(),
            row.shape.as_slice(),
            row.anchors.as_flattened()
        ])?;
    }
    Ok(())
}

// Keep the checked file handle open until commit. An old image path may
// now contain a different build, or the image may be unavailable entirely.
fn victim(db: &Connection, keep: &str, selected: &[String]) -> Result<Option<(String, PeFile)>> {
    let mut query = db.prepare(
        "SELECT image,source FROM index_status WHERE image!=?1 AND algorithm=?2 ORDER BY rowid",
    )?;
    let mut candidates = query.query(params![keep, ALGORITHM])?;
    while let Some(row) = candidates.next()? {
        let sha: String = row.get(0)?;
        if selected.contains(&sha) {
            continue;
        }
        let source: String = row.get(1)?;
        if Path::new(&source).is_absolute()
            && let Ok(mut file) = PeFile::open(Path::new(&source))
            && file.sha256().is_ok_and(|digest| digest == sha)
        {
            return Ok(Some((sha, file)));
        }
    }
    Ok(None)
}
