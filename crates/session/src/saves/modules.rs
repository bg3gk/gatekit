//! Ordered native modules as declared in one archive. The engine can change
//! the list during startup or loading. A declaration in an earlier save does
//! not identify the modules active in the next world.
use crate::fail;
use gatekit_packages::{changes::valid_uuid, lsf, storage::Module};
use std::{collections::BTreeSet, io};

#[derive(Debug, serde::Serialize)]
pub struct SavedModule<'a> {
    pub uuid: String,
    pub name: &'a str,
    pub folder: &'a str,
    pub version64: &'a str,
}

/// Follow the direct metadata path. A descriptor from another branch
/// cannot establish a saved dependency. An absent table and an explicit
/// empty table carry different information.
pub fn saved_modules(tree: &[lsf::Node]) -> io::Result<Option<Vec<SavedModule<'_>>>> {
    let mut parent = None;
    for key in ["MetaData", "MetaData", "ModuleSettings", "Mods"] {
        let mut matches = tree
            .iter()
            .enumerate()
            .filter(|(_, n)| n.parent == parent && n.name == key);
        let Some((index, _)) = matches.next() else {
            if key == "ModuleSettings" {
                return Ok(None);
            }
            return Err(fail(&format!("Missing {key} in save module table")));
        };
        if matches.next().is_some() {
            return Err(fail(&format!("Ambiguous {key} in save module table")));
        }
        parent = Some(index);
    }
    let mut modules = Vec::new();
    let mut seen = BTreeSet::new();
    for node in tree.iter().filter(|n| n.parent == parent) {
        if node.name != "ModuleShortDesc" {
            return Err(fail("Unexpected save module table member"));
        }
        let field = |name: &str| {
            node.attrs
                .get(name)
                .map(String::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| fail(&format!("Missing saved module field {name}")))
        };
        let uuid = field("UUID")?.to_ascii_lowercase();
        if !valid_uuid(&uuid) || !seen.insert(uuid.clone()) {
            return Err(fail("Invalid or duplicate saved module UUID"));
        }
        let version64 = field("Version64")?;
        if !version64.bytes().all(|b| b.is_ascii_digit()) || version64.parse::<u64>().is_err() {
            return Err(fail("Invalid saved module Version64"));
        }
        modules.push(SavedModule {
            uuid,
            name: field("Name")?,
            folder: field("Folder")?,
            version64,
        });
    }
    Ok(Some(modules))
}

/// No package digest is inferred from a UUID or a BG3 MD5 field.
pub fn observed(rows: &[SavedModule<'_>]) -> Vec<Module> {
    rows.iter()
        .map(|m| Module {
            uuid: m.uuid.clone(),
            version: m.version64.into(),
            sha256: None,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Comparison {
    NoMetadata,
    InvalidMetadata,
    NoSnapshotList,
    /// The first zero-based position whose identity or Version64 differs.
    Different {
        index: usize,
    },
    /// This confirms the ordered UUIDs and Version64 only.
    SameDeclarations,
}

pub fn compare_result(
    expected: Option<&[Module]>,
    recorded: &io::Result<Option<Vec<Module>>>,
) -> Comparison {
    match recorded {
        Ok(observed) => compare(expected, observed.as_deref()),
        Err(_) => Comparison::InvalidMetadata,
    }
}

pub fn compare(expected: Option<&[Module]>, recorded: Option<&[Module]>) -> Comparison {
    let Some(recorded) = recorded else {
        return Comparison::NoMetadata;
    };
    let Some(expected) = expected else {
        return Comparison::NoSnapshotList;
    };
    for (index, (left, right)) in expected.iter().zip(recorded).enumerate() {
        if !left.uuid.eq_ignore_ascii_case(&right.uuid) || left.version != right.version {
            return Comparison::Different { index };
        }
    }
    if recorded.len() != expected.len() {
        return Comparison::Different {
            index: recorded.len().min(expected.len()),
        };
    }
    Comparison::SameDeclarations
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn declarations_require_ordered_identity_and_version() {
        let mut rows = observed(&[
            SavedModule {
                uuid: "11111111-1111-1111-1111-111111111111".into(),
                name: "One",
                folder: "One",
                version64: "7",
            },
            SavedModule {
                uuid: "22222222-2222-2222-2222-222222222222".into(),
                name: "Two",
                folder: "Two",
                version64: "3",
            },
        ]);
        let original = rows.clone();
        let check = |saved: &[Module]| compare(Some(&original), Some(saved));
        assert_eq!(compare(None, Some(&rows)), Comparison::NoSnapshotList);
        assert_eq!(compare(Some(&rows), None), Comparison::NoMetadata);
        assert_eq!(compare(Some(&[]), Some(&[])), Comparison::SameDeclarations);
        assert_eq!(check(&rows[..1]), Comparison::Different { index: 1 });
        rows[0].sha256 = Some("a".repeat(64));
        assert_eq!(check(&rows), Comparison::SameDeclarations);
        rows[1].version = "4".into();
        assert_eq!(check(&rows), Comparison::Different { index: 1 });
        rows.reverse();
        assert_eq!(check(&rows), Comparison::Different { index: 0 });
    }
}
