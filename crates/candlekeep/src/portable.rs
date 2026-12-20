//! A portable copy of the durable tables. A symbol snapshot alone omits
//! withdrawals, historical binding evidence and changes without a symbol.
use crate::{Result, Store, error, jsonl};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, BufRead, Write};

#[cfg(test)]
mod tests;

const HEADER: &str = r#"{"format":"candlekeep-portable","version":1}"#;
const WITH_FINDINGS: &str = r#"{"format":"candlekeep-portable","version":2}"#;
const MAIN: &str = "main.";
const STAGING: &str = "temp.incoming_";

// Fields and ordering are part of the format. SQL identifiers never come
// from the supplied catalog. Keep dependencies ahead of their references.
struct Table {
    name: &'static str,
    columns: &'static str,
    key: &'static str,
}

const TABLES: &[Table] = &[
    Table {
        name: "image",
        columns: "sha256,name,product,build,variant,image_size",
        key: "sha256",
    },
    Table {
        name: "symbol",
        columns: "id,kind,name,revision",
        key: "id",
    },
    Table {
        name: "revision",
        columns: "revision,kind,symbol,author",
        key: "revision",
    },
    Table {
        name: "alias",
        columns: "symbol,name",
        key: "symbol,name",
    },
    Table {
        name: "note",
        columns: "revision,symbol,author,text",
        key: "revision",
    },
    Table {
        name: "binding",
        columns: "symbol,image,rva,length,method,evidence",
        key: "symbol,image,rva",
    },
    Table {
        name: "binding_evidence",
        columns: "revision,symbol,image,rva,author,text,length",
        key: "revision",
    },
    Table {
        name: "excluded_binding",
        columns: "symbol,image,rva",
        key: "symbol,image,rva",
    },
    Table {
        name: "finding",
        columns: "revision,subject,digest,fact,provenance",
        key: "revision",
    },
];

fn tables(db: &Connection) -> Result<&'static [Table]> {
    if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? == 1 {
        Ok(&TABLES[..TABLES.len() - 1])
    } else {
        Ok(TABLES)
    }
}

/// The digest covers the canonical header and complete records with LF endings.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableSummary {
    pub revision: i64,
    pub records: u64,
    pub sha256: String,
}

impl Store {
    /// Load a self-contained read-only catalog without a database or index file.
    pub fn from_portable(input: impl BufRead) -> Result<Self> {
        let mut store = Self::initialize(Connection::open_in_memory()?)?;
        store.import_portable(input)?;
        store.0.pragma_update(None, "query_only", true)?;
        Ok(store)
    }

    /// Write a single committed revision, including manual bindings and exclusions.
    /// This contains all local evidence. Review it before sharing the output.
    pub fn export_portable(&self, out: &mut impl Write) -> Result<PortableSummary> {
        let tx = self.0.unchecked_transaction()?;
        let result = export(&tx, MAIN, out)?;
        tx.commit()?;
        Ok(result)
    }

    /// Reconstruct a catalog offline, or advance along the same revision history.
    /// An older input cannot overwrite local work. Divergent histories require
    /// reconciliation because v1 records lack globally unique operation IDs.
    /// Returns the resulting local catalog summary.
    pub fn import_portable(&mut self, input: impl BufRead) -> Result<PortableSummary> {
        let tx = self.0.transaction()?;
        let current = export(&tx, MAIN, &mut io::sink())?;
        // On first install, stream into SQLite in one transaction. Only a
        // merge needs the second set of durable records for comparison.
        if current.records == 0 {
            let restored = read_records(&tx, MAIN, input)?;
            tx.commit()?;
            return Ok(restored);
        }
        let incoming = read_records(&tx, STAGING, input)?;
        let result = if incoming == current {
            current
        } else if incoming.revision > current.revision {
            require_prefix(&tx, MAIN, STAGING, current.revision)?;
            apply(&tx, current.revision)?;
            let restored = export(&tx, MAIN, &mut io::sink())?;
            if restored != incoming {
                return Err(error("portable catalog differs after reconstruction"));
            }
            restored
        } else if incoming.revision < current.revision {
            require_prefix(&tx, STAGING, MAIN, incoming.revision)?;
            current
        } else {
            return Err(error("different catalogs at the same revision"));
        };
        for table in tables(&tx)? {
            tx.execute(&format!("DROP TABLE temp.incoming_{}", table.name), [])?;
        }
        tx.commit()?;
        Ok(result)
    }
}

fn export(db: &Connection, prefix: &str, out: &mut impl Write) -> Result<PortableSummary> {
    let mut hash = Sha256::new();
    let mut records = 0;
    let mut write = |line: &str| -> io::Result<()> {
        hash.update(line.as_bytes());
        hash.update(b"\n");
        writeln!(out, "{line}")
    };
    let tables = tables(db)?;
    // Adding an empty research table must preserve the original digest.
    let has_findings = tables.len() == TABLES.len()
        && db
            .prepare(&format!("SELECT 1 FROM {prefix}finding LIMIT 1"))?
            .exists([])?;
    write(if has_findings { WITH_FINDINGS } else { HEADER })?;
    for Table { name, columns, key } in tables {
        let fields = columns
            .split(',')
            .map(|field| format!("'{field}',{field}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = db.prepare(&format!(
            "SELECT json_object('table','{name}',{fields}) FROM {prefix}{name} ORDER BY {key}"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            write(row.get_ref(0)?.as_str()?)?;
            records += 1;
        }
    }
    let revision = db.query_row(
        &format!("SELECT coalesce(max(revision),0) FROM {prefix}revision"),
        [],
        |r| r.get(0),
    )?;
    let summary = PortableSummary {
        revision,
        records,
        sha256: format!("{:x}", hash.finalize()),
    };
    jsonl(out, &summary)?;
    Ok(summary)
}

fn read_records(db: &Connection, prefix: &str, input: impl BufRead) -> Result<PortableSummary> {
    let mut lines = input.lines();
    let tables = tables(db)?;
    let header = match lines.next().transpose()?.as_deref() {
        Some(HEADER) => HEADER,
        Some(WITH_FINDINGS) if tables.len() == TABLES.len() => WITH_FINDINGS,
        Some(WITH_FINDINGS) => {
            return Err(error(
                "migrate the target catalog before importing findings",
            ));
        }
        _ => return Err(error("expected a Candlekeep portable catalog")),
    };
    let mut hash = Sha256::new();
    hash.update(header);
    hash.update(b"\n");
    let mut inserts = Vec::new();
    for Table { name, columns, key } in tables {
        if prefix == STAGING {
            db.execute_batch(&format!(
                "CREATE TEMP TABLE incoming_{name} AS SELECT {columns} FROM main.{name} WHERE 0;
                 CREATE UNIQUE INDEX temp.incoming_{name}_key ON incoming_{name}({key});"
            ))?;
        }
        let values = columns
            .split(',')
            .map(|field| format!("json_extract(?1,'$.{field}')"))
            .collect::<Vec<_>>()
            .join(",");
        inserts.push(db.prepare(&format!(
            "INSERT INTO {prefix}{name}({columns}) VALUES({values})"
        ))?);
    }
    if prefix == STAGING {
        db.execute(
            "CREATE INDEX temp.incoming_evidence_location ON incoming_binding_evidence(symbol,image,rva)",
            [],
        )?;
    }
    #[derive(Deserialize)]
    struct Tag<'a> {
        table: &'a str,
    }
    let mut index = 0;
    for line in lines.by_ref() {
        let line = line?;
        let Ok(tag) = serde_json::from_str::<Tag>(&line) else {
            let summary: PortableSummary = serde_json::from_str(&line)?;
            if lines.next().transpose()?.is_some()
                || summary.sha256 != format!("{:x}", hash.finalize())
                || export(db, prefix, &mut io::sink())? != summary
            {
                return Err(error("corrupt or noncanonical Candlekeep portable catalog"));
            }
            validate(db, prefix)?;
            return Ok(summary);
        };
        while tables.get(index).is_some_and(|t| t.name != tag.table) {
            index += 1;
        }
        let insert = inserts
            .get_mut(index)
            .ok_or_else(|| error(format!("unknown or out-of-order table {}", tag.table)))?;
        insert.execute([&line])?;
        hash.update(line);
        hash.update(b"\n");
    }
    Err(error("missing portable catalog summary"))
}

// Foreign keys don't check the subject of an evidence revision, the symbol
// head, or that a location fits its image. These are required by the reader.
fn validate(db: &Connection, p: &str) -> Result<()> {
    let invalid = format!(
        "SELECT 'image' FROM {p}image WHERE length(sha256)!=64 OR sha256 GLOB '*[^0-9a-f]*'
             OR image_size NOT BETWEEN 1 AND 4294967295
         UNION ALL
         SELECT 'symbol head' FROM {p}symbol s LEFT JOIN (
             SELECT symbol,max(revision) AS head,sum(kind='symbol') AS creations
             FROM {p}revision GROUP BY symbol
         ) r ON r.symbol=s.id
         WHERE s.id<=0 OR s.revision IS NOT r.head OR r.creations IS NOT 1
         UNION ALL
         SELECT 'symbol reference' FROM (
             SELECT symbol FROM {p}revision WHERE symbol IS NOT NULL
             UNION ALL SELECT symbol FROM {p}alias
             UNION ALL SELECT symbol FROM {p}binding
             UNION ALL SELECT symbol FROM {p}excluded_binding
         ) refs LEFT JOIN {p}symbol s ON refs.symbol=s.id WHERE s.id IS NULL
         UNION ALL
         SELECT 'revision' FROM {p}revision r LEFT JOIN {p}note n USING(revision)
             LEFT JOIN {p}binding_evidence b USING(revision)
         WHERE r.revision<=0 OR (r.kind='note')!=(n.revision IS NOT NULL)
             OR (r.kind IN ('image','index','finding'))!=(r.symbol IS NULL)
             OR (n.revision IS NOT NULL AND (n.symbol IS NOT r.symbol OR n.author IS NOT r.author))
             OR (b.revision IS NOT NULL AND (r.kind!='bind' OR b.symbol IS NOT r.symbol OR b.author IS NOT r.author))
         UNION ALL
         SELECT 'revision reference' FROM (
             SELECT revision FROM {p}note UNION ALL SELECT revision FROM {p}binding_evidence
         ) refs LEFT JOIN {p}revision r USING(revision) WHERE r.revision IS NULL
         UNION ALL
         SELECT 'binding method' FROM {p}binding b
         WHERE method NOT IN ('observed','matched','reviewed') OR
             (method='reviewed' AND NOT EXISTS (
                 SELECT 1 FROM {p}binding_evidence e
                 WHERE e.symbol=b.symbol AND e.image=b.image AND e.rva=b.rva))
         UNION ALL
         SELECT 'evidence location' FROM {p}binding_evidence e
             LEFT JOIN {p}binding b USING(symbol,image,rva)
             LEFT JOIN {p}excluded_binding x USING(symbol,image,rva)
         WHERE b.symbol IS NULL AND x.symbol IS NULL
         UNION ALL
         SELECT 'image span' FROM (
             SELECT image,rva,length FROM {p}binding
             UNION ALL SELECT image,rva,length FROM {p}binding_evidence
             UNION ALL SELECT image,rva,NULL FROM {p}excluded_binding
         ) loc LEFT JOIN {p}image i ON loc.image=i.sha256
         WHERE i.sha256 IS NULL OR loc.rva<0 OR loc.length<1 OR loc.rva+coalesce(loc.length,1)>i.image_size"
    );
    let mut query = db.prepare(&invalid)?;
    if let Some(row) = query.query([])?.next()? {
        return Err(error(format!(
            "invalid portable {}",
            row.get::<_, String>(0)?
        )));
    }
    if tables(db)?.len() == TABLES.len() {
        crate::research::validate(db, p)?;
    } else if db
        .prepare(&format!("SELECT 1 FROM {p}revision WHERE kind='finding'"))?
        .exists([])?
    {
        return Err(error("missing research table for finding revision"));
    }
    Ok(())
}

// Counters alone do not establish ancestry. The longer history must preserve
// the immutable records, prior spellings and locations, including withdrawals.
fn require_prefix(db: &Connection, old: &str, new: &str, tip: i64) -> Result<()> {
    for Table { name, columns, .. } in tables(db)? {
        let check = match *name {
            "symbol" => {
                format!("SELECT id,kind FROM {old}symbol EXCEPT SELECT id,kind FROM {new}symbol")
            }
            "alias" => format!(
                "SELECT symbol,name FROM {old}alias
                 UNION SELECT id,name FROM {old}symbol WHERE name IS NOT NULL
                 EXCEPT SELECT symbol,name FROM {new}alias
                 EXCEPT SELECT id,name FROM {new}symbol"
            ),
            "binding" => format!(
                "SELECT symbol,image,rva FROM {old}binding
                 EXCEPT SELECT symbol,image,rva FROM {new}binding
                 EXCEPT SELECT symbol,image,rva FROM {new}excluded_binding"
            ),
            _ => format!(
                "SELECT {columns} FROM {old}{name} EXCEPT SELECT {columns} FROM {new}{name}"
            ),
        };
        if db.prepare(&check)?.exists([])? {
            return Err(error(format!("conflicting portable {name} history")));
        }
        if matches!(*name, "revision" | "note" | "binding_evidence" | "finding") {
            let backfill = format!(
                "SELECT {columns} FROM {new}{name} WHERE revision<=?1
                 EXCEPT SELECT {columns} FROM {old}{name}"
            );
            if db.prepare(&backfill)?.exists([tip])? {
                return Err(error(format!("conflicting portable {name} revision")));
            }
        }
        // A new note advances the symbol head but cannot change the binding,
        // display name or aliases. Compare the projection per operation.
        let (fields, owner, changes) = match *name {
            "symbol" => ("id,name", "id", "'symbol','rename'"),
            "alias" => (*columns, "symbol", "'rename','alias'"),
            "binding" => (
                *columns,
                "symbol",
                "'symbol','bind','unbind','match','match-invalidated'",
            ),
            "excluded_binding" => (*columns, "symbol", "'unbind'"),
            _ => continue,
        };
        for (left, right) in [(old, new), (new, old)] {
            let unchanged = format!(
                "SELECT {fields} FROM {left}{name}
                 WHERE {owner} NOT IN (SELECT symbol FROM {new}revision
                     WHERE revision>?1 AND symbol IS NOT NULL AND kind IN ({changes}))
                 EXCEPT SELECT {fields} FROM {right}{name}"
            );
            if db.prepare(&unchanged)?.exists([tip])? {
                return Err(error(format!("conflicting portable {name} state")));
            }
        }
    }
    let changed = format!(
        "SELECT 1 FROM {old}binding o JOIN {new}binding n USING(symbol,image,rva)
         WHERE (o.evidence!=n.evidence OR o.method='reviewed' AND n.method!='reviewed'
                OR o.length IS NOT NULL AND o.length IS NOT n.length)
           AND NOT EXISTS (SELECT 1 FROM {new}excluded_binding x
             WHERE x.symbol=o.symbol AND x.image=o.image AND x.rva=o.rva)"
    );
    if db.prepare(&changed)?.exists([])? {
        return Err(error("conflicting portable binding provenance"));
    }
    Ok(())
}

fn apply(db: &Connection, tip: i64) -> Result<()> {
    // The projection can change after a rename or unbind. Rebuild it only
    // after checking the history. Keep the image rows and all local indexes.
    for table in ["alias", "binding"] {
        db.execute(
            &format!(
                "DELETE FROM main.{table}
                 WHERE symbol IN (SELECT id FROM temp.incoming_symbol WHERE revision>?1)"
            ),
            [tip],
        )?;
    }
    for Table { name, columns, .. } in tables(db)? {
        let conflict = if *name == "symbol" {
            "DO UPDATE SET name=excluded.name,revision=excluded.revision
             WHERE symbol.revision<excluded.revision"
        } else {
            "DO NOTHING"
        };
        db.execute(
            &format!(
                "INSERT INTO main.{name}({columns})
                 SELECT {columns} FROM temp.incoming_{name} WHERE true ON CONFLICT {conflict}"
            ),
            [],
        )?;
    }
    Ok(())
}
