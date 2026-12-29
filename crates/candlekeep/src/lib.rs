//! External repository for named locations in independently identified executable images.
//! Start with [`Store`] and identify the [`Image`] before resolving a [`Symbol`].
//! Use [`research`] for evidence and [`BindingEvidence`] for reviewed locations.
mod matching;
mod model;
mod portable;
pub mod research;

use gatekit_binary::pe::PeFile;
pub use matching::{Candidate, IndexReport};
pub use model::{Binding, BindingEvidence, Change, Image, Location, Note, Symbol};
pub use portable::PortableSummary;
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const CATALOG: &str = concat!(
    include_str!("schema.sql"),
    "\n",
    include_str!("research.sql")
);
const TIMEOUT: Duration = Duration::from_secs(10);

fn error(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    std::io::Error::other(message.into()).into()
}

pub struct Store(Connection);

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub struct RenameConflict {
    pub current: Symbol,
}

impl std::fmt::Display for RenameConflict {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "symbol {} changed. Current revision is {}",
            self.current.id, self.current.revision
        )
    }
}

impl std::error::Error for RenameConflict {}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let store = Self::initialize(Connection::open(path)?)?;
        enable_wal(&store.0, std::thread::sleep)?;
        store.0.pragma_update(None, "synchronous", "FULL")?;
        Ok(store)
    }

    fn initialize(mut db: Connection) -> Result<Self> {
        db.busy_timeout(TIMEOUT)?;
        // Keep transient tables out of the host's global SQLite temp folder.
        db.pragma_update(None, "temp_store", "MEMORY")?;
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = tx.pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))?;
        if id == 0
            && tx.query_row("SELECT count(*) FROM sqlite_schema", [], |r| {
                r.get::<_, i64>(0)
            })? == 0
        {
            tx.execute_batch(CATALOG)?;
        }
        check_schema(&tx, CATALOG, "catalog")?;
        tx.commit()?;
        Ok(Self(db))
    }

    pub fn open_read_only(path: &Path) -> Result<Self> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(TIMEOUT)?;
        db.pragma_update(None, "temp_store", "MEMORY")?;
        check_schema(&db, CATALOG, "catalog")?;
        Ok(Self(db))
    }

    pub fn register_image(
        &mut self,
        path: &Path,
        product: &str,
        build: &str,
        variant: &str,
    ) -> Result<Image> {
        let (image, _) = open_image(path, product, build, variant)?;
        self.put_image(&image)?;
        Ok(image)
    }

    pub fn put_image(&mut self, image: &Image) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_image(&tx, image)?;
        tx.commit()?;
        Ok(())
    }

    pub fn images(&self) -> Result<Vec<Image>> {
        let mut stmt = self.0.prepare(
            "SELECT sha256,name,product,build,variant,image_size FROM image
             ORDER BY product,build,variant,name,sha256",
        )?;
        Ok(stmt
            .query_map([], image_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn symbolize(
        &mut self,
        location: &Location,
        kind: &str,
        name: Option<&str>,
        author: &str,
    ) -> Result<Symbol> {
        let location = normalized(location)?;
        valid_text(kind, "symbol kind")?;
        valid_text(author, "author")?;
        if let Some(name) = name {
            valid_text(name, "name")?;
        }
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        validate_span(&tx, &location, None)?;

        // A retry of the same observation returns its symbol. A distinct name can
        // intentionally describe a second concept at a folded address.
        let existing: Option<i64> = tx
            .query_row(
                "SELECT s.id FROM symbol s JOIN binding b ON b.symbol=s.id
             WHERE b.image=?1 AND b.rva=?2 AND s.kind=?3
             AND (s.name IS ?4 OR EXISTS (SELECT 1 FROM alias a WHERE a.symbol=s.id AND a.name=?4))
             ORDER BY s.id LIMIT 1",
                params![location.image_sha256, location.rva, kind, name],
                |r| r.get(0),
            )
            .optional()?;
        let id = if let Some(id) = existing {
            id
        } else {
            tx.execute(
                "INSERT INTO symbol(kind,name,revision) VALUES(?1,?2,0)",
                params![kind, name],
            )?;
            let id = tx.last_insert_rowid();
            insert_binding(&tx, id, &location, None, "observed", "")?;
            revise(&tx, Some(id), "symbol", author)?;
            id
        };
        let value = load_symbol(&tx, id)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn show(&self, id: &str) -> Result<Symbol> {
        let tx = self.0.unchecked_transaction()?;
        let value = load_symbol(&tx, parse_id(id)?)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn at(&self, location: &Location) -> Result<Vec<Symbol>> {
        let mut values = self.at_many(std::slice::from_ref(location))?;
        Ok(values.pop().unwrap_or_default())
    }

    pub fn at_many(&self, locations: &[Location]) -> Result<Vec<Vec<Symbol>>> {
        Ok(self.at_many_with_revision(locations)?.1)
    }

    /// Return the catalog revision and one result per location in input order.
    /// All names, comments and bindings come from the same read snapshot.
    pub fn at_many_with_revision(&self, locations: &[Location]) -> Result<(i64, Vec<Vec<Symbol>>)> {
        let tx = self.0.unchecked_transaction()?;
        let revision = catalog_revision(&tx)?;
        let mut output = Vec::with_capacity(locations.len());
        {
            let mut query =
                tx.prepare("SELECT symbol FROM binding WHERE image=?1 AND rva=?2 ORDER BY symbol")?;
            for location in locations {
                let loc = normalized(location)?;
                let ids = query.query_map(params![loc.image_sha256, loc.rva], |r| r.get(0))?;
                output.push(ids.map(|id| load_symbol(&tx, id?)).collect::<Result<_>>()?);
            }
        }
        tx.commit()?;
        Ok((revision, output))
    }

    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<Symbol>> {
        valid_text(query, "query")?;
        let tx = self.0.unchecked_transaction()?;
        let rows = {
            let mut stmt = tx.prepare(
                "SELECT s.id FROM symbol s
                 WHERE instr(lower(s.name),lower(?1))>0 OR EXISTS
                 (SELECT 1 FROM alias a WHERE a.symbol=s.id AND instr(lower(a.name),lower(?1))>0)
                 ORDER BY s.name IS NOT ?1,s.name,s.id LIMIT ?2",
            )?;
            stmt.query_map(params![query, limit], |r| r.get(0))?
                .map(|id| load_symbol(&tx, id?))
                .collect::<Result<_>>()?
        };
        tx.commit()?;
        Ok(rows)
    }

    /// Resolve an exact ID, name or alias. Keep every matching identity and
    /// optionally restrict returned bindings to a specific image.
    pub fn resolve(&self, query: &str, image: Option<&str>) -> Result<Vec<Symbol>> {
        valid_text(query, "symbol query")?;
        let image = image.map(digest).transpose()?;
        let tx = self.0.unchecked_transaction()?;
        let symbols = {
            let mut stmt = tx.prepare(
                "SELECT s.id FROM symbol s
                 WHERE (s.id=?1 OR s.name=?2 COLLATE NOCASE OR EXISTS
                     (SELECT 1 FROM alias a WHERE a.symbol=s.id AND a.name=?2 COLLATE NOCASE))
                 AND (?3 IS NULL OR EXISTS (SELECT 1 FROM binding b WHERE b.symbol=s.id AND b.image=?3))
                 ORDER BY s.id",
            )?;
            stmt.query_map(params![parse_id(query).ok(), query, image], |r| r.get(0))?
                .map(|id| {
                    let mut symbol = load_symbol(&tx, id?)?;
                    if let Some(image) = &image {
                        symbol
                            .bindings
                            .retain(|binding| &binding.location.image_sha256 == image);
                    }
                    Ok(symbol)
                })
                .collect::<Result<_>>()?
        };
        tx.commit()?;
        Ok(symbols)
    }

    /// Stream a coherent, ordered snapshot with one JSON object per line.
    pub fn export_jsonl(&self, out: &mut impl Write) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        let revision = catalog_revision(&tx)?;
        jsonl(
            out,
            &serde_json::json!({"type":"candlekeep","revision":revision}),
        )?;
        {
            let mut images = tx.prepare(
                "SELECT sha256,name,product,build,variant,image_size FROM image ORDER BY sha256",
            )?;
            for image in images.query_map([], image_row)? {
                jsonl(out, &serde_json::json!({"type":"image","image":image?}))?;
            }
            let mut symbols = tx.prepare("SELECT id FROM symbol ORDER BY id")?;
            for id in symbols.query_map([], |r| r.get(0))? {
                jsonl(
                    out,
                    &serde_json::json!({"type":"symbol","symbol":load_symbol(&tx,id?)?}),
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn rename(&mut self, id: &str, name: &str, author: &str, expected: i64) -> Result<Symbol> {
        valid_text(name, "name")?;
        valid_text(author, "author")?;
        let id = parse_id(id)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = load_symbol(&tx, id)?;
        if old.name.as_deref() != Some(name) {
            if old.revision != expected {
                return Err(Box::new(RenameConflict { current: old }));
            }
            if let Some(old_name) = &old.name {
                tx.execute(
                    "INSERT OR IGNORE INTO alias VALUES(?1,?2)",
                    params![id, old_name],
                )?;
            }
            tx.execute(
                "DELETE FROM alias WHERE symbol=?1 AND name=?2",
                params![id, name],
            )?;
            tx.execute("UPDATE symbol SET name=?2 WHERE id=?1", params![id, name])?;
            revise(&tx, Some(id), "rename", author)?;
        }
        let value = load_symbol(&tx, id)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn add_alias(&mut self, id: &str, name: &str, author: &str) -> Result<Symbol> {
        valid_text(name, "alias")?;
        valid_text(author, "author")?;
        let id = parse_id(id)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = load_symbol(&tx, id)?;
        if old.name.as_deref() != Some(name)
            && tx.execute(
                "INSERT OR IGNORE INTO alias VALUES(?1,?2)",
                params![id, name],
            )? != 0
        {
            revise(&tx, Some(id), "alias", author)?;
        }
        let value = load_symbol(&tx, id)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn note(&mut self, id: &str, text: &str, author: &str) -> Result<Symbol> {
        valid_text(text, "note")?;
        valid_text(author, "author")?;
        let id = parse_id(id)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !tx
            .prepare("SELECT 1 FROM note WHERE symbol=?1 AND author=?2 AND text=?3")?
            .exists(params![id, author, text])?
        {
            let revision = revise(&tx, Some(id), "note", author)?;
            tx.execute(
                "INSERT INTO note VALUES(?1,?2,?3,?4)",
                params![revision, id, author, text],
            )?;
        }
        let value = load_symbol(&tx, id)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn bind(
        &mut self,
        id: &str,
        location: &Location,
        length: Option<u32>,
        evidence: &str,
        author: &str,
    ) -> Result<Symbol> {
        let location = normalized(location)?;
        valid_text(evidence, "evidence")?;
        valid_text(author, "author")?;
        let id = parse_id(id)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        validate_span(&tx, &location, length)?;
        let changed = tx.execute(
            "INSERT INTO binding VALUES(?1,?2,?3,?4,'reviewed',?5)
             ON CONFLICT(symbol,image,rva) DO UPDATE SET
               length=coalesce(binding.length,excluded.length), method='reviewed'
             WHERE binding.method!='reviewed' OR (binding.length IS NULL AND excluded.length IS NOT NULL)",
            params![id, location.image_sha256, location.rva, length, evidence],
        )?;
        let already_recorded: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM binding_evidence WHERE symbol=?1 AND image=?2
             AND rva=?3 AND author=?4 AND text=?5 AND length IS ?6)",
            params![
                id,
                location.image_sha256,
                location.rva,
                author,
                evidence,
                length
            ],
            |r| r.get(0),
        )?;
        if changed != 0 || !already_recorded {
            let revision = revise(&tx, Some(id), "bind", author)?;
            if !already_recorded {
                tx.execute(
                    "INSERT INTO binding_evidence VALUES(?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        revision,
                        id,
                        location.image_sha256,
                        location.rva,
                        author,
                        evidence,
                        length
                    ],
                )?;
            }
        }
        let value = load_symbol(&tx, id)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn unbind(&mut self, id: &str, location: &Location, author: &str) -> Result<Symbol> {
        let location = normalized(location)?;
        valid_text(author, "author")?;
        let id = parse_id(id)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute(
            "DELETE FROM binding WHERE symbol=?1 AND image=?2 AND rva=?3",
            params![id, location.image_sha256, location.rva],
        )? != 0
        {
            tx.execute(
                "INSERT OR IGNORE INTO excluded_binding VALUES(?1,?2,?3)",
                params![id, location.image_sha256, location.rva],
            )?;
            revise(&tx, Some(id), "unbind", author)?;
            matching::invalidate_matches(&tx, &location, Some(id))?;
        }
        let value = load_symbol(&tx, id)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn changes_since(&self, after: i64, limit: u32) -> Result<Vec<Change>> {
        let mut stmt = self.0.prepare(
            "SELECT revision,kind,symbol,author FROM revision WHERE revision>?1
             ORDER BY revision LIMIT ?2",
        )?;
        Ok(stmt
            .query_map(params![after, limit], |r| {
                Ok(Change {
                    revision: r.get(0)?,
                    kind: r.get(1)?,
                    symbol_id: r.get::<_, Option<i64>>(2)?.map(display_id),
                    author: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
}

// Another initializer can acquire RESERVED after our schema commit. WAL
// conversion promotes a read lock to EXCLUSIVE, so SQLite can return BUSY
// without invoking its busy handler to avoid a deadlock. Finalize the PRAGMA
// before waiting so the other writer can commit. Never replay schema writes.
fn enable_wal(db: &Connection, mut wait: impl FnMut(Duration)) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    let mut backoff = Duration::from_millis(1);
    loop {
        match db.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0)) {
            Ok(mode) if mode == "wal" => return Ok(()),
            Ok(_) => {
                return Err(error(
                    "Candlekeep requires SQLite WAL on a local filesystem",
                ));
            }
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(e.into());
                }
                wait(backoff.min(remaining));
                backoff = (backoff * 2).min(Duration::from_millis(50));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

// Compare the required tables against the same DDL used to create them.
// Local tables outside that contract do not participate in portable data.
fn check_schema(db: &Connection, ddl: &str, kind: &str) -> Result<()> {
    fn layout(db: &Connection) -> rusqlite::Result<std::collections::BTreeMap<String, String>> {
        db.prepare(
            r#"SELECT t.name, json_array(application_id, t.strict, t.wr,
                (SELECT json_group_array(json_array(name,type,"notnull",pk,hidden) ORDER BY cid)
                 FROM pragma_table_xinfo(t.name,'main')),
                (SELECT json_group_array(json_array("table","from","to",on_update,on_delete) ORDER BY id,seq)
                 FROM pragma_foreign_key_list(t.name,'main')),
                (SELECT json_group_array(json_array(i.origin,i.partial,
                    (SELECT json_group_array(json_array(name,coll) ORDER BY seqno)
                     FROM pragma_index_xinfo(i.name,'main') WHERE key)) ORDER BY i.name)
                 FROM pragma_index_list(t.name,'main') i WHERE i."unique"))
               FROM pragma_table_list t, pragma_application_id
               WHERE t.schema='main' AND t.type='table'"#,
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
    }
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(ddl)?;
    let actual = layout(db)?;
    for (table, fields) in layout(&expected)? {
        if actual.get(&table) != Some(&fields) {
            return Err(error(format!(
                "incompatible Candlekeep {kind} table {table}"
            )));
        }
    }
    Ok(())
}

fn jsonl(out: &mut impl Write, value: &impl serde::Serialize) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

fn display_id(id: i64) -> String {
    format!("ck:{id}")
}

fn parse_id(id: &str) -> Result<i64> {
    id.strip_prefix("ck:")
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| error("use the stable symbol ID, e.g. ck:1"))
}

fn valid_text(value: &str, label: &str) -> Result<()> {
    if value.trim().is_empty() || value.contains('\0') {
        return Err(error(format!("{label} must contain text and no NUL")));
    }
    Ok(())
}

fn digest(value: &str) -> Result<String> {
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(error(
            "image identity must be a SHA-256 digest (64 hexadecimal digits)",
        ));
    }
    Ok(value.to_ascii_lowercase())
}

fn normalized(loc: &Location) -> Result<Location> {
    Ok(Location {
        image_sha256: digest(&loc.image_sha256)?,
        rva: loc.rva,
    })
}

fn open_image(path: &Path, product: &str, build: &str, variant: &str) -> Result<(Image, PeFile)> {
    let mut pe = PeFile::open(path)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| error("PE path must have a Unicode filename"))?;
    let image = Image {
        sha256: pe.sha256()?,
        name: name.into(),
        product: product.into(),
        build: build.into(),
        variant: variant.into(),
        image_size: pe.info.image_size,
    };
    Ok((image, pe))
}

fn image_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Image> {
    Ok(Image {
        sha256: r.get(0)?,
        name: r.get(1)?,
        product: r.get(2)?,
        build: r.get(3)?,
        variant: r.get(4)?,
        image_size: r.get(5)?,
    })
}

fn insert_image(db: &Connection, image: &Image) -> Result<()> {
    let sha = digest(&image.sha256)?;
    for (field, label) in [
        (&image.name, "image name"),
        (&image.product, "product"),
        (&image.build, "build"),
        (&image.variant, "variant"),
    ] {
        valid_text(field, label)?;
    }
    let added = db.execute(
        "INSERT INTO image VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(sha256) DO NOTHING",
        params![
            sha,
            image.name,
            image.product,
            image.build,
            image.variant,
            image.image_size
        ],
    )?;
    if added != 0 {
        revise(db, None, "image", "candlekeep")?;
    } else {
        let existing = db.query_row(
            "SELECT sha256,name,product,build,variant,image_size FROM image WHERE sha256=?1",
            [&sha],
            image_row,
        )?;
        if existing.product != image.product
            || existing.build != image.build
            || existing.variant != image.variant
            || existing.image_size != image.image_size
        {
            return Err(error(
                "image hash already has other product, build, variant or size metadata",
            ));
        }
    }
    Ok(())
}

fn validate_span(db: &Connection, loc: &Location, length: Option<u32>) -> Result<()> {
    let size: Option<u32> = db
        .query_row(
            "SELECT image_size FROM image WHERE sha256=?1",
            [&loc.image_sha256],
            |r| r.get(0),
        )
        .optional()?;
    if size.is_none_or(|size| {
        length == Some(0) || u64::from(loc.rva) + u64::from(length.unwrap_or(1)) > u64::from(size)
    }) {
        return Err(error("unregistered image or binding outside image extent"));
    }
    Ok(())
}

fn insert_binding(
    db: &Connection,
    id: i64,
    loc: &Location,
    length: Option<u32>,
    method: &str,
    evidence: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO binding VALUES(?1,?2,?3,?4,?5,?6)",
        params![id, loc.image_sha256, loc.rva, length, method, evidence],
    )?;
    Ok(())
}

fn catalog_revision(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("SELECT coalesce(max(revision),0) FROM revision", [], |r| {
        r.get(0)
    })
}

fn revise(db: &Connection, id: Option<i64>, kind: &str, author: &str) -> Result<i64> {
    db.execute(
        "INSERT INTO revision(kind,symbol,author) VALUES(?1,?2,?3)",
        params![kind, id, author],
    )?;
    let revision = db.last_insert_rowid();
    if let Some(id) = id {
        db.execute(
            "UPDATE symbol SET revision=?2 WHERE id=?1",
            params![id, revision],
        )?;
    }
    Ok(revision)
}

fn load_symbol(db: &Connection, id: i64) -> Result<Symbol> {
    let (kind, name, revision) = db
        .query_row(
            "SELECT kind,name,revision FROM symbol WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| error(format!("unknown symbol {}", display_id(id))))?;
    let aliases = db
        .prepare_cached("SELECT name FROM alias WHERE symbol=?1 ORDER BY name")?
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let notes = db
        .prepare_cached("SELECT revision,author,text FROM note WHERE symbol=?1 ORDER BY revision")?
        .query_map([id], |r| {
            Ok(Note {
                revision: r.get(0)?,
                author: r.get(1)?,
                text: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut bindings: Vec<Binding> = db.prepare_cached("SELECT image,rva,length,method,evidence FROM binding WHERE symbol=?1 ORDER BY image,rva")?
        .query_map([id], |r| Ok(Binding {
            location: Location { image_sha256:r.get(0)?, rva:r.get(1)? },
            length:r.get(2)?, method:r.get(3)?, evidence:r.get(4)?, observations:Vec::new(),
        }))?.collect::<rusqlite::Result<_>>()?;
    let mut observations = db.prepare_cached(
        "SELECT revision,author,text,length FROM binding_evidence
         WHERE symbol=?1 AND image=?2 AND rva=?3 ORDER BY revision",
    )?;
    for binding in &mut bindings {
        binding.observations = observations
            .query_map(
                params![id, binding.location.image_sha256, binding.location.rva],
                |r| {
                    Ok(BindingEvidence {
                        revision: r.get(0)?,
                        author: r.get(1)?,
                        text: r.get(2)?,
                        length: r.get(3)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(Symbol {
        id: display_id(id),
        name,
        kind,
        revision,
        aliases,
        notes,
        bindings,
    })
}
