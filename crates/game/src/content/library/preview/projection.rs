//! Project only active mixed conflicts into the private profile. Keep all
//! original archives and loose files owned by their initial providers.
use super::*;
use gatekit_i18n::Entry;
use std::rc::Rc;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Managed {
    pub target: String,
    pub path: PathBuf,
    pub digest: String,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Plan {
    pub groups: BTreeMap<Variant, Vec<Entry>>,
    pub changes: BTreeMap<Rc<Managed>, BTreeMap<String, BTreeSet<String>>>,
}

impl Plan {
    pub fn replace(&mut self, provider: &Rc<Managed>, path: &str, handle: &str) {
        self.changes
            .entry(provider.clone())
            .or_default()
            .entry(path.to_owned())
            .or_default()
            .insert(handle.into());
    }

    pub fn publish(self, files: &mut project::Collect<'_>, language: &str) -> io::Result<()> {
        for (provider, members) in &self.changes {
            if native::loose_path(&provider.target).is_some() {
                let bytes = self.project_loose(provider, members, language)?;
                files.derived_loose(&provider.target, &provider.path, &bytes)?;
                continue;
            }
            let mut archive = Archive::open(&provider.path)?;
            if digest(&provider.path)? != provider.digest {
                return Err(fail("Import changed during compilation"));
            }
            let replacements = self.replacements(&mut archive, members, language)?;
            if !replacements.is_empty() {
                files.derived(&provider.target, &provider.path, &replacements, |output| {
                    archive.derive(output, &replacements)
                })?;
            }
        }
        for (variant, rows) in self.groups {
            localization::publish(files, language, variant, &rows)?;
        }
        Ok(())
    }

    pub(super) fn project_loose(
        &self,
        provider: &Managed,
        members: &BTreeMap<String, BTreeSet<String>>,
        language: &str,
    ) -> io::Result<Vec<u8>> {
        let path = native::loose_path(&provider.target)
            .ok_or_else(|| fail("Invalid loose localization path"))?;
        let handles = members
            .get(path)
            .filter(|_| members.len() == 1)
            .ok_or_else(|| fail("Mismatched loose localization target"))?;
        let bytes = native::loose_bytes(&provider.path, &provider.digest)?;
        self.rewrite(path, language, &bytes, handles, &mut Budget::default())
    }

    pub fn replacements(
        &self,
        archive: &mut Archive,
        members: &BTreeMap<String, BTreeSet<String>>,
        language: &str,
    ) -> io::Result<BTreeMap<String, Vec<u8>>> {
        let mut replacements = BTreeMap::new();
        let mut input = 64usize << 20;
        let mut budget = Budget::default();
        for (path, handles) in members {
            let bytes = archive.read_bounded(path, input)?;
            input -= bytes.len();
            let next = self.rewrite(path, language, &bytes, handles, &mut budget)?;
            replacements.insert(path.clone(), next);
        }
        Ok(replacements)
    }

    fn rewrite(
        &self,
        path: &str,
        language: &str,
        bytes: &[u8],
        handles: &BTreeSet<String>,
        budget: &mut Budget,
    ) -> io::Result<Vec<u8>> {
        let member =
            native::member(path, language)?.ok_or_else(|| fail("Invalid projected member"))?;
        let winners = self
            .groups
            .get(&member.variant)
            .ok_or_else(|| fail("Missing localization winners"))?;
        let rows = gatekit_i18n::native_entries(bytes, member.binary, budget.rows)
            .map_err(io::Error::other)?;
        budget.rows -= rows.len();
        let mut replacements = BTreeMap::new();
        for row in rows.iter().filter(|row| handles.contains(&row.handle)) {
            let index = winners
                .binary_search_by(|v| v.handle.cmp(&row.handle))
                .map_err(|_| fail("Missing resolved handle"))?;
            replacements.insert(row.handle.as_str(), &winners[index]);
        }
        if replacements.len() != handles.len() {
            return Err(fail("Missing projected translation"));
        }
        let result = if member.binary {
            // Preserve unknown LOCA layout extensions by declining to write
            // them through the canonical codec.
            if gatekit_i18n::loca::write(&rows).map_err(io::Error::other)? != bytes {
                return Err(fail("Cannot project a noncanonical LOCA layout"));
            }
            let overhead = bytes.len() - rows.iter().map(|r| r.text.len()).sum::<usize>();
            let mut remaining = budget.bytes.checked_sub(overhead).ok_or_else(oversized)?;
            let mut next = Vec::with_capacity(rows.len());
            for row in rows.iter() {
                let row = replacements
                    .get(row.handle.as_str())
                    .copied()
                    .unwrap_or(row);
                remaining = remaining
                    .checked_sub(row.text.len())
                    .ok_or_else(oversized)?;
                next.push(row.clone());
            }
            gatekit_i18n::loca::write(&next)
        } else {
            gatekit_i18n::xml::rewrite(bytes, &replacements, rows.len(), budget.bytes)
        }
        .map_err(io::Error::other)?;
        budget.bytes = budget
            .bytes
            .checked_sub(result.len())
            .ok_or_else(oversized)?;
        Ok(result)
    }
}

struct Budget {
    bytes: usize,
    rows: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            bytes: 64 << 20,
            rows: 262144,
        }
    }
}
fn oversized() -> io::Error {
    fail("Projected localization exceeds 64 MiB")
}
