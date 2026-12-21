//! Resolve supported physical collisions without rewriting a source archive.
//! LSPK priority applies to an entire volume, so only the contested Store
//! ranges go into a higher-priority, transaction-owned PAK.
use super::{
    Index,
    catalog::{Catalog, Member},
    stats::Input,
};
use crate::fail;
use gatekit_packages::projection::{self, Data, standalone};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    ops::Range,
    path::PathBuf,
};

#[cfg(test)]
mod tests;

pub(crate) const TARGET: &str = "Mods/GateKitDirect.pak";
const PRIORITY: u8 = u8::MAX;

#[derive(Debug, Serialize)]
pub struct Contribution {
    pub provider: String,
    pub priority: Option<u8>,
    pub length: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Conflict {
    pub path: String,
    pub contributions: Vec<Contribution>,
    pub winner: Option<String>,
    pub reason: &'static str,
    pub target: Option<&'static str>,
    pub priority: Option<u8>,
}

pub(super) fn eligible(path: &str) -> bool {
    projection::direct_override(path)
        || path.split_once('/').is_some_and(|(root, tail)| {
            root.eq_ignore_ascii_case("Video") && tail.to_ascii_lowercase().ends_with(".bk2")
        })
}

pub(super) fn conflict<'a>(members: impl Iterator<Item = Member<'a>>) -> Option<Conflict> {
    let mut members = members.peekable();
    let first = members.peek()?.path();
    if !eligible(first) {
        return None;
    }
    let rows = members.collect::<Vec<_>>();
    if rows.len() < 2 {
        return None;
    }
    let last = *rows.last()?;
    let mut providers = BTreeSet::new();
    let error = if rows.iter().any(|m| !providers.insert(m.provider())) {
        Some("One provider supplies the same path more than once")
    } else if rows.iter().any(|m| m.path() != first) {
        Some("Conflicting path spelling")
    } else if rows.iter().any(|m| m.archive_priority().is_none()) {
        Some("Loose path precedence is not established for this resource")
    } else if rows.iter().any(|m| m.archive_priority() == Some(PRIORITY)) {
        Some("No higher native priority is available")
    } else if rows
        .iter()
        .any(|m| m.size().is_none_or(|size| size == 0) || m.stored().is_none())
    {
        Some(
            "Direct conflict requires nonempty Store members in single-volume non-solid v18 archives",
        )
    } else {
        None
    };
    let supported = error.is_none();
    Some(Conflict {
        path: last.path().to_owned(),
        contributions: rows
            .iter()
            .map(|m| Contribution {
                provider: m.provider().to_owned(),
                priority: m.archive_priority(),
                length: m.size(),
            })
            .collect(),
        winner: supported.then(|| last.provider().to_owned()),
        reason: error.unwrap_or("Last provider in resolved content order"),
        target: supported.then_some(TARGET),
        priority: supported.then_some(PRIORITY),
    })
}

#[derive(Default)]
pub(crate) struct Plan {
    pub conflicts: Vec<Conflict>,
    members: BTreeMap<String, (PathBuf, Range<u64>)>,
    pins: BTreeMap<PathBuf, File>,
    routes: Vec<File>,
}

impl Plan {
    pub(crate) fn open(inputs: &[Input], indexes: &[Index]) -> io::Result<Self> {
        let mut plan = Self::default();
        if inputs.len() < 2 {
            return Ok(plan);
        }
        let catalog = Catalog::load(None, inputs, indexes, eligible)?;
        for group in catalog.groups() {
            let rows = group.collect::<Vec<_>>();
            let Some(conflict) = conflict(rows.iter().copied()) else {
                continue;
            };
            if conflict.winner.is_some() {
                let (path, range) = rows.last().unwrap().stored().unwrap();
                if !plan.pins.contains_key(path) {
                    plan.routes.extend(gatekit_session::hold_route(
                        path.parent()
                            .ok_or_else(|| fail("Missing archive parent"))?,
                    )?);
                    plan.pins.insert(
                        path.to_owned(),
                        gatekit_session::packages::source::regular(path)?,
                    );
                }
                plan.members
                    .insert(conflict.path.clone(), (path.to_owned(), range));
            }
            plan.conflicts.push(conflict);
        }
        plan.conflicts.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(plan)
    }

    pub(crate) fn validate(&self) -> io::Result<()> {
        if let Some(c) = self.conflicts.iter().find(|c| c.winner.is_none()) {
            return Err(fail(&format!("Cannot project {}: {}", c.path, c.reason)));
        }
        Ok(())
    }

    pub(crate) fn key(&mut self) -> io::Result<Option<String>> {
        self.validate()?;
        if self.members.is_empty() {
            return Ok(None);
        }
        let mut hash = Sha256::new();
        hash.update(b"GateKit direct Store LSPK");
        hash.update([PRIORITY]);
        for (name, (path, range)) in &self.members {
            hash.update((name.len() as u64).to_le_bytes());
            hash.update(name.as_bytes());
            let len = range.end - range.start;
            hash.update(len.to_le_bytes());
            let source = self.pins.get_mut(path).unwrap();
            source.seek(SeekFrom::Start(range.start))?;
            if io::copy(&mut source.take(len), &mut hash)? != len {
                return Err(fail("Truncated direct member"));
            }
        }
        Ok(Some(format!("{:x}", hash.finalize())))
    }

    pub(crate) fn write(&self, output: &mut File) -> io::Result<()> {
        let members = self
            .members
            .iter()
            .map(|(name, (path, range))| projection::Member {
                name,
                game_path: Some(name),
                data: Data::Range(path, range.clone()),
            })
            .collect::<Vec<_>>();
        standalone::write_with_priority(output, &members, PRIORITY)
    }
}
