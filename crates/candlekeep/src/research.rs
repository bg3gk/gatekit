//! Portable subjects, observations and independent operation reviews.
//! Each subject has one append-only history. A digest names an entry across
//! catalogs, while the revision orders commits in a particular catalog.
use crate::{Location, Result, Store, digest, error, revise, valid_text};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub subject: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
    pub fact: Fact,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub source_sha256: String,
    pub record: String,
    pub timestamp: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Fact {
    Subject {
        name: String,
        kind: String,
        scope: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        symbols: Vec<SymbolRef>,
    },
    Rename {
        name: String,
        expected: String,
        reason: String,
    },
    Observation(Box<Observation>),
    Review {
        observation: String,
        operation: Operation,
        status: Status,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected: Option<String>,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_revision: Option<i64>,
    },
}

/// Names alone are ambiguous. Retain the exact image and address of each
/// related symbol even if its name or current binding later changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SymbolRef {
    pub name: String,
    pub kind: String,
    pub location: Location,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub key: String,
    pub origin: Origin,
    pub source: String,
    pub source_sha256: String,
    pub source_key: String,
    pub method: String,
    pub scope: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<Receipt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub key: String,
    /// An absent body is an unresolved reference. Never synthesize a body
    /// from a report or publish the contents of a private save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub renderer: String,
    pub executable: String,
    pub module: String,
    /// Resource packages have a digest but no PE ranges.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub package: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Observation,
    Lead,
    Reference,
    /// A scoped read of an identified private artifact. The artifact and
    /// receipt body remain with their owner.
    Private,
    Fixture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Location,
    Read,
    Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Candidate,
    Fixture,
    Verified,
    Stale,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub revision: i64,
    pub digest: String,
    pub finding: Finding,
}

#[derive(Debug, Serialize)]
pub struct ReceiptView {
    pub observation: Entry,
    /// Only current reviews on this exact observation. History remains
    /// accessible through the subject, including withdrawn reviews.
    pub reviews: Vec<Entry>,
}

/// Local only. The observation digest binds this body to its exact source,
/// subject and target. Opening it does not change the public review.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivateReceipt {
    pub observation_sha256: String,
    pub body: String,
}

impl ReceiptView {
    /// Read one owner's receipt without opening any paths inside it.
    pub fn private_body(&self, input: impl std::io::BufRead) -> Result<String> {
        let Fact::Observation(record) = &self.observation.finding.fact else {
            return Err(error("expected a private observation"));
        };
        let expected = record
            .receipt
            .as_ref()
            .filter(|receipt| record.origin == Origin::Private && receipt.body.is_none())
            .and_then(|receipt| receipt.body_sha256.as_deref())
            .ok_or_else(|| error("expected a private receipt digest"))?;
        let mut selected = None;
        for row in input.lines() {
            let receipt: PrivateReceipt =
                serde_json::from_str(&row?).map_err(|_| error("invalid private receipt record"))?;
            if receipt.observation_sha256 != self.observation.digest {
                continue;
            }
            if selected.is_some() {
                return Err(error("ambiguous private receipt"));
            }
            if format!("{:x}", Sha256::digest(receipt.body.as_bytes())) != expected {
                return Err(error("private receipt does not match the observation"));
            }
            selected = Some(receipt.body);
        }
        selected.ok_or_else(|| error("missing private receipt"))
    }
}

impl Finding {
    pub fn digest(&self) -> Result<String> {
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(self)?)))
    }
}

#[derive(Default)]
struct History {
    entries: Vec<Entry>,
    name: Option<usize>,
    observations: BTreeMap<String, usize>,
    receipts: BTreeMap<String, usize>,
    traces: BTreeMap<String, usize>,
    reviews: BTreeMap<(Target, Operation), usize>,
}

fn canonical_sha(value: &str) -> Result<()> {
    if digest(value)? != value {
        return Err(error("expected a lowercase SHA-256 digest"));
    }
    Ok(())
}

impl History {
    fn read(db: &Connection, prefix: &str, subject: &str) -> Result<Self> {
        let mut result = Self::default();
        let mut stmt = db.prepare(&format!(
            "SELECT f.revision, f.digest, r.author, f.fact, f.provenance FROM {prefix}finding f
             JOIN {prefix}revision r USING(revision)
             WHERE f.subject=?1 ORDER BY f.revision"
        ))?;
        let mut rows = stmt.query([subject])?;
        while let Some(row) = rows.next()? {
            let json: String = row.get(3)?;
            let provenance: Option<String> = row.get(4)?;
            let finding = Finding {
                subject: subject.into(),
                author: row.get(2)?,
                provenance: provenance
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?,
                fact: serde_json::from_str(&json)?,
            };
            let digest: String = row.get(1)?;
            if finding.digest()? != digest
                || serde_json::to_string(&finding.fact)? != json
                || finding
                    .provenance
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?
                    != provenance
            {
                return Err(error("finding digest or canonical representation differs"));
            }
            result.push(
                db,
                prefix,
                Entry {
                    revision: row.get(0)?,
                    digest,
                    finding,
                },
            )?;
        }
        Ok(result)
    }

    fn push(&mut self, db: &Connection, p: &str, entry: Entry) -> Result<()> {
        let index = self.entries.len();
        valid_text(&entry.finding.subject, "subject")?;
        valid_text(&entry.finding.author, "author")?;
        if let Some(source) = &entry.finding.provenance {
            canonical_sha(&source.source_sha256)?;
            valid_text(&source.record, "source record")?;
            valid_text(&source.timestamp, "source timestamp")?;
        }
        let fact = &entry.finding.fact;
        if (index == 0) != matches!(fact, Fact::Subject { .. }) {
            return Err(error("each history must start with exactly one subject"));
        }
        match fact {
            Fact::Subject {
                name,
                kind,
                scope,
                symbols,
            } => {
                valid_text(name, "name")?;
                valid_text(kind, "subject kind")?;
                valid_text(scope, "scope")?;
                for link in symbols {
                    validate_link(db, p, link)?;
                }
                self.name = Some(index);
            }
            Fact::Rename {
                name,
                expected,
                reason,
            } => {
                valid_text(name, "name")?;
                valid_text(reason, "rename reason")?;
                if self.name.map(|i| &self.entries[i].digest) != Some(expected) {
                    return Err(error("subject spelling changed since review"));
                }
                self.name = Some(index);
            }
            Fact::Observation(obs) => {
                obs.validate(db, p)?;
                if self.observations.insert(obs.key.clone(), index).is_some() {
                    return Err(error("observation key already identifies another record"));
                }
                if let Some(receipt) = &obs.receipt
                    && self.receipts.insert(receipt.key.clone(), index).is_some()
                {
                    return Err(error("receipt already has an observation"));
                }
                if let Some(key) = &obs.trace
                    && self.traces.insert(key.clone(), index).is_some()
                {
                    return Err(error("trace already has an observation"));
                }
            }
            Fact::Review {
                observation,
                operation,
                status,
                expected,
                reason,
                source_revision,
            } => {
                valid_text(reason, "review reason")?;
                if source_revision.is_some_and(|r| r <= 0) {
                    return Err(error("invalid source revision"));
                }
                let i = self
                    .observations
                    .get(observation)
                    .ok_or("unknown observation")?;
                let Fact::Observation(obs) = &self.entries[*i].finding.fact else {
                    unreachable!()
                };
                let target = obs.target.as_ref().ok_or("review requires a target")?;
                let key = (target.clone(), *operation);
                let previous = self.reviews.get(&key).map(|&i| &self.entries[i]);
                if previous.map(|entry| &entry.digest) != expected.as_ref() {
                    return Err(error("operation review has advanced"));
                }
                match status {
                    Status::Verified
                        if obs.origin != Origin::Observation
                            && !(obs.origin == Origin::Private
                                && *operation == Operation::Read) =>
                    {
                        return Err(error("only direct observations can verify an operation"));
                    }
                    Status::Fixture if obs.origin != Origin::Fixture => {
                        return Err(error("fixture status requires fixture evidence"));
                    }
                    Status::Stale
                        if !matches!(
                            previous.map(|e| &e.finding.fact),
                            Some(Fact::Review { status: Status::Verified, observation: prior, .. })
                            if prior == observation
                        ) =>
                    {
                        return Err(error("withdrawal must identify the verified observation"));
                    }
                    _ => {}
                }
                if *operation == Operation::Location
                    && *status == Status::Verified
                    && (target.package
                        || !matches!(&self.entries[0].finding.fact,
                        Fact::Subject { symbols, .. }
                        if symbols.iter().any(|s| s.location.image_sha256 == target.module)))
                {
                    return Err(error("a verified location needs a symbol in this module"));
                }
                self.reviews.insert(key, index);
            }
        }
        self.entries.push(entry);
        Ok(())
    }
}

fn validate_link(db: &Connection, p: &str, link: &SymbolRef) -> Result<()> {
    valid_text(&link.name, "symbol reference")?;
    valid_text(&link.kind, "symbol kind")?;
    canonical_sha(&link.location.image_sha256)?;
    let count: i64 = db.query_row(
        &format!(
            "SELECT count(*) FROM {p}symbol s WHERE s.kind=?1
           AND (s.name=?2 OR EXISTS (SELECT 1 FROM {p}alias a WHERE a.symbol=s.id AND name=?2))
           AND s.id IN (SELECT symbol FROM {p}binding WHERE image=?3 AND rva=?4
                        UNION SELECT symbol FROM {p}excluded_binding WHERE image=?3 AND rva=?4)"
        ),
        params![
            link.kind,
            link.name,
            link.location.image_sha256,
            link.location.rva
        ],
        |r| r.get(0),
    )?;
    if count != 1 {
        return Err(error("unresolved or ambiguous subject symbol"));
    }
    Ok(())
}

impl Observation {
    fn validate(&self, db: &Connection, p: &str) -> Result<()> {
        for (field, label) in [
            (&self.key, "observation key"),
            (&self.source, "source"),
            (&self.source_key, "source key"),
            (&self.method, "method"),
            (&self.scope, "scope"),
            (&self.summary, "summary"),
        ] {
            valid_text(field, label)?;
        }
        canonical_sha(&self.source_sha256)?;
        if let Some(target) = &self.target {
            canonical_sha(&target.executable)?;
            canonical_sha(&target.module)?;
            if !db
                .prepare(&format!(
                    "SELECT 1 FROM {p}image e WHERE e.variant=?1 AND e.sha256=?2
                     AND (?4 OR EXISTS(SELECT 1 FROM {p}image m WHERE m.sha256=?3))"
                ))?
                .exists(params![
                    target.renderer,
                    target.executable,
                    target.module,
                    target.package || self.origin == Origin::Reference
                ])?
            {
                return Err(error("unknown observation renderer, executable or module"));
            }
        }
        if let Some(trace) = &self.trace {
            valid_text(trace, "trace key")?;
        }
        if self.origin == Origin::Private && self.receipt.is_none() {
            return Err(error("private observations require a receipt digest"));
        }
        if let Some(receipt) = &self.receipt {
            valid_text(&receipt.key, "receipt key")?;
            match (&receipt.body, &receipt.body_sha256, self.origin) {
                (Some(body), None, Origin::Observation | Origin::Fixture | Origin::Lead) => {
                    valid_text(body, "receipt")?
                }
                (None, None, Origin::Reference) => {}
                (None, Some(hash), Origin::Private) => canonical_sha(hash)?,
                _ => return Err(error("inconsistent receipt availability")),
            }
        }
        Ok(())
    }
}

fn require_research(db: &Connection) -> Result<()> {
    if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? < 2 {
        return Err(error(
            "this catalog requires an explicit Candlekeep migration",
        ));
    }
    Ok(())
}

pub(super) fn validate(db: &Connection, p: &str) -> Result<()> {
    let missing = format!(
        "SELECT 1 FROM {p}finding f LEFT JOIN {p}revision r USING(revision)
         WHERE r.kind IS NOT 'finding'
         UNION ALL SELECT 1 FROM {p}revision r LEFT JOIN {p}finding f USING(revision)
         WHERE r.kind='finding' AND f.revision IS NULL
         UNION ALL SELECT 1 FROM {p}finding GROUP BY digest HAVING count(*)>1"
    );
    if db.prepare(&missing)?.exists([])? {
        return Err(error("missing or duplicate portable finding"));
    }
    let mut subjects = db.prepare(&format!("SELECT DISTINCT subject FROM {p}finding"))?;
    for subject in subjects.query_map([], |r| r.get::<_, String>(0))? {
        History::read(db, p, &subject?)?;
    }
    Ok(())
}

impl Store {
    /// Load the histories for one comparison at a single catalog revision.
    /// The read transaction ends before the caller opens any large artifacts.
    pub fn research_snapshot(&self, subjects: &[&str]) -> Result<Snapshot> {
        let tx = self.0.unchecked_transaction()?;
        require_research(&tx)?;
        let revision = tx.query_row("SELECT coalesce(max(revision),0) FROM revision", [], |r| {
            r.get(0)
        })?;
        let mut histories = BTreeMap::new();
        for &subject in subjects {
            valid_text(subject, "subject")?;
            histories.insert(subject.to_owned(), History::read(&tx, "main.", subject)?);
        }
        tx.commit()?;
        Ok(Snapshot {
            revision,
            histories,
        })
    }

    /// Import a complete group atomically. A replay of identical findings
    /// does not roll back a local rename or a later review.
    pub fn record_findings(&mut self, findings: &[Finding]) -> Result<Vec<Entry>> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_research(&tx)?;
        let mut output = Vec::new();
        for finding in findings {
            let digest = finding.digest()?;
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT revision FROM finding WHERE digest=?1",
                    [&digest],
                    |r| r.get(0),
                )
                .optional()?;
            let revision = if let Some(id) = existing {
                id
            } else {
                let id = revise(&tx, None, "finding", &finding.author)?;
                tx.execute(
                    "INSERT INTO finding VALUES(?1,?2,?3,?4,?5)",
                    params![
                        id,
                        finding.subject,
                        digest,
                        serde_json::to_string(&finding.fact)?,
                        finding
                            .provenance
                            .as_ref()
                            .map(serde_json::to_string)
                            .transpose()?
                    ],
                )?;
                id
            };
            output.push(Entry {
                revision,
                digest,
                finding: finding.clone(),
            });
        }
        let subjects: std::collections::BTreeSet<_> = findings.iter().map(|f| &f.subject).collect();
        for subject in subjects {
            History::read(&tx, "main.", subject)?;
        }
        tx.commit()?;
        Ok(output)
    }

    pub fn findings(&self, subject: &str) -> Result<Vec<Entry>> {
        let tx = self.0.unchecked_transaction()?;
        require_research(&tx)?;
        let history = History::read(&tx, "main.", subject)?;
        tx.commit()?;
        Ok(history.entries)
    }

    pub fn subjects(&self, query: &str) -> Result<Vec<String>> {
        require_research(&self.0)?;
        valid_text(query, "subject or name")?;
        let mut stmt = self.0.prepare(
            "SELECT DISTINCT subject FROM finding WHERE subject=?1 OR json_extract(fact,'$.name')=?1
             ORDER BY subject"
        )?;
        Ok(stmt
            .query_map([query], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Return a receipt only under its exact subject and observation.
    /// Missing bodies remain explicit references.
    pub fn receipt(&self, subject: &str, receipt: &str) -> Result<ReceiptView> {
        let tx = self.0.unchecked_transaction()?;
        require_research(&tx)?;
        let history = History::read(&tx, "main.", subject)?;
        let &index = history
            .receipts
            .get(receipt)
            .ok_or("unknown receipt for subject")?;
        let observation = history.entries[index].clone();
        let Fact::Observation(obs) = &observation.finding.fact else {
            unreachable!()
        };
        let reviews = history.reviews.values().map(|&i| &history.entries[i])
            .filter(|e| matches!(&e.finding.fact, Fact::Review { observation, .. } if observation == &obs.key))
            .cloned().collect();
        tx.commit()?;
        Ok(ReceiptView {
            observation,
            reviews,
        })
    }

    pub fn qualification(
        &self,
        subject: &str,
        target: &Target,
        operation: Operation,
    ) -> Result<Option<Entry>> {
        let tx = self.0.unchecked_transaction()?;
        require_research(&tx)?;
        let history = History::read(&tx, "main.", subject)?;
        let review = history
            .reviews
            .get(&(target.clone(), operation))
            .map(|&i| history.entries[i].clone());
        tx.commit()?;
        Ok(review)
    }
}

pub struct Snapshot {
    pub revision: i64,
    histories: BTreeMap<String, History>,
}

#[derive(Clone, Copy)]
pub struct Review<'a> {
    pub version: &'a Entry,
    pub status: Status,
    pub observation: &'a Observation,
}

impl Snapshot {
    pub fn subject(&self, id: &str) -> Option<&Fact> {
        Some(&self.histories.get(id)?.entries.first()?.finding.fact)
    }

    pub fn observation(&self, subject: &str, key: &str) -> Option<&Observation> {
        let history = self.histories.get(subject)?;
        let index = *history.observations.get(key)?;
        match &history.entries[index].finding.fact {
            Fact::Observation(observation) => Some(observation),
            _ => None,
        }
    }

    pub fn current(
        &self,
        subject: &str,
        target: &Target,
        operation: Operation,
    ) -> Option<Review<'_>> {
        let history = self.histories.get(subject)?;
        let index = *history.reviews.get(&(target.clone(), operation))?;
        let version = &history.entries[index];
        let Fact::Review {
            status,
            observation,
            ..
        } = &version.finding.fact
        else {
            return None;
        };
        Some(Review {
            version,
            status: *status,
            observation: self.observation(subject, observation)?,
        })
    }

    /// An older read can describe an independent checkpoint. A withdrawal or
    /// any intervening unverified read on this target breaks its continuity.
    pub fn verified_read(&self, subject: &str, key: &str) -> Option<&Observation> {
        let selected = self.observation(subject, key)?;
        let target = selected.target.as_ref()?;
        let history = self.histories.get(subject)?;
        for entry in history.entries.iter().rev() {
            let Fact::Review {
                operation: Operation::Read,
                status,
                observation,
                ..
            } = &entry.finding.fact
            else {
                continue;
            };
            let other = self.observation(subject, observation)?;
            if other.target.as_ref() != Some(target) {
                continue;
            }
            if *status != Status::Verified {
                return None;
            }
            if key == observation {
                return Some(selected);
            }
        }
        None
    }
}
