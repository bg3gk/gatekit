//! Native Stats share the field resolver used by author packages. A changed
//! definition is emitted at its actual virtual path, never in a new patch
//! file whose order the consumer might interpret differently.
use crate::{invalid, resources::*};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};
mod parse;
#[cfg(test)]
mod tests;

pub const OWNER: &str = "gatekit/bg3";
pub const SPELL: &str = "gatekit/bg3/spell";
pub const LIST: &str = "gatekit/bg3/spell-list";

/// Exported Stats keys in source order, including previous definitions.
pub fn definitions(text: &str) -> io::Result<impl Iterator<Item = (String, String)>> {
    Ok(parse::parse(text)?
        .into_iter()
        .filter(|e| !e.name.is_empty() && !e.kind.is_empty())
        .map(|e| (e.kind, e.name)))
}
const FIELDS: &[&str] = &[
    "Level",
    "TargetRadius",
    "UseCosts",
    "ContainerSpells",
    "Cooldown",
    "SpellFlags",
    "SpellProperties",
    "SpellRoll",
    "SpellSuccess",
    "SpellFail",
    "TargetConditions",
    "RequirementConditions",
    "RequirementEvents",
];

pub fn key(id: &str) -> Key {
    Key {
        schema: SPELL.into(),
        id: id.into(),
    }
}
pub fn schema() -> Schema {
    contract(SPELL, "Spells", FIELDS)
}
pub fn list_schema() -> Schema {
    contract(LIST, "SpellLists", &["Spells"])
}
fn contract(id: &str, directory: &str, fields: &[&str]) -> Schema {
    Schema {
        id: id.into(),
        directory: directory.into(),
        fields: fields
            .iter()
            .map(|&name| Field {
                path: vec![name.into()],
                kind: Kind::Text,
                list: matches!(name, "ContainerSpells" | "Spells"),
                unique: false,
                required: false,
                unit: None,
                reference: None,
                min: None,
                max: None,
                reset: None,
            })
            .collect(),
    }
}

#[derive(Default)]
pub struct Catalog {
    sources: BTreeMap<String, Document>,
    diagnostics: Vec<String>,
}
struct Document {
    lists: Option<Vec<parse::Entry>>,
    provider: String,
    path: String,
    text: String,
}

/// Keeps validated source spans alive while Prepare inserts operations
/// at the owner's queue position. Source spans remain generation-local.
pub struct Projection {
    sources: Vec<Document>,
    winners: BTreeMap<Key, (usize, parse::Entry)>,
    diagnostics: Vec<String>,
    definitions: BTreeMap<(String, String), BTreeSet<String>>,
    paths: BTreeMap<(String, u64), String>,
}

pub struct ListSpan {
    pub uuid: String,
    pub spells: Option<std::ops::Range<usize>>,
}

pub struct Plan {
    originals: BTreeMap<String, String>,
    pub indexes: Vec<Index>,
    pub resolution: Resolution,
    pub files: BTreeMap<String, Vec<u8>>,
    pub diagnostics: Vec<String>,
    /// (Stats type, name) to defining providers, including non-spell types.
    pub definitions: BTreeMap<(String, String), BTreeSet<String>>,
    /// Source virtual path for the definition in this generation.
    pub paths: BTreeMap<(String, u64), String>,
}
impl Plan {
    pub fn into_parts(mut self) -> (Vec<Index>, Resolution, Outputs) {
        let files = self
            .files
            .into_iter()
            .map(|(path, bytes)| {
                let digest = self
                    .originals
                    .remove(&path)
                    .expect("Every changed native file has an input");
                (path, (digest, bytes))
            })
            .collect();
        (self.indexes, self.resolution, files)
    }
}

pub type Outputs = BTreeMap<String, (String, Vec<u8>)>;

impl Catalog {
    pub fn add(&mut self, provider: &str, path: &str, bytes: Vec<u8>) -> io::Result<()> {
        crate::path::relative(path)?;
        let text = String::from_utf8(bytes)
            .map_err(|_| invalid(format!("Expected UTF-8 Stats: {path}")))?;
        self.add_file(provider, path, text, None)
    }

    pub fn add_lists(
        &mut self,
        provider: &str,
        path: &str,
        text: String,
        records: Vec<ListSpan>,
    ) -> io::Result<()> {
        crate::path::relative(path)?;
        let mut entries = vec![];
        for ListSpan { uuid: name, spells } in records {
            if spells
                .clone()
                .is_some_and(|range| text.get(range).is_none())
            {
                return Err(invalid("Invalid native SpellList range"));
            }
            entries.push(parse::Entry {
                kind: "SpellList".into(),
                name,
                values: spells
                    .into_iter()
                    .map(|range| ("Spells".into(), range))
                    .collect(),
                ..Default::default()
            });
        }
        self.add_file(provider, path, text, Some(entries))
    }

    fn add_file(
        &mut self,
        provider: &str,
        path: &str,
        text: String,
        lists: Option<Vec<parse::Entry>>,
    ) -> io::Result<()> {
        let doc = Document {
            lists,
            provider: provider.into(),
            path: path.into(),
            text,
        };
        if let Some(old) = self.sources.insert(path.to_uppercase(), doc) {
            self.diagnostics
                .push(format!("{path}: {provider} supersedes {}", old.provider));
        }
        Ok(())
    }

    pub fn finish(self, indexes: Vec<Index>, choices: &[Decision]) -> io::Result<Plan> {
        let (indexes, projection) = self.compile(indexes)?;
        projection.finish(indexes, choices)
    }

    pub fn compile(mut self, mut indexes: Vec<Index>) -> io::Result<(Vec<Index>, Projection)> {
        let contract = schema();
        let digest = contract.digest()?;
        let owner = indexes
            .first_mut()
            .filter(|i| i.package == OWNER)
            .ok_or_else(|| invalid("Missing stock Stats owner"))?;
        owner.schemas.push(contract);
        let list_contract = list_schema();
        let list_digest = list_contract.digest()?;
        owner.schemas.push(list_contract);
        let positions = indexes
            .iter()
            .enumerate()
            .map(|(p, i)| (i.package.clone(), p))
            .collect::<BTreeMap<_, _>>();
        let mut sources = self.sources.into_values().collect::<Vec<_>>();
        for doc in &sources {
            if !positions.contains_key(&doc.provider) {
                return Err(invalid("Unranked Stats source"));
            }
        }
        sources.sort_by_key(|doc| positions[&doc.provider]);
        let mut definitions = BTreeMap::<(String, String), BTreeSet<String>>::new();
        let mut entries = Vec::new();
        let mut blocked = BTreeSet::new();
        let mut children = BTreeMap::<String, BTreeSet<String>>::new();
        let mut seen = BTreeSet::new();
        let mut local = BTreeSet::new();
        let mut invalid_lists = BTreeSet::new();
        for (number, doc) in sources.iter_mut().enumerate() {
            let bucket = positions[&doc.provider];
            let rows = match doc.lists.take() {
                Some(lists) => lists,
                None => {
                    parse::parse(&doc.text).map_err(|e| invalid(format!("{}: {e}", doc.path)))?
                }
            };
            for entry in rows {
                if entry.kind == "SpellList" {
                    if !local.insert((bucket, entry.kind.clone(), entry.name.clone())) {
                        invalid_lists.insert(entry.name.clone());
                        self.diagnostics.push(format!(
                            "Ambiguous SpellList {} in {}",
                            entry.name, doc.provider
                        ));
                    }
                    entries.push((number, entry));
                    continue;
                }
                if definitions.len() >= 1 << 20 {
                    return Err(invalid("Stats record budget exceeded"));
                }
                definitions
                    .entry((entry.kind.clone(), entry.name.clone()))
                    .or_default()
                    .insert(doc.provider.clone());
                if entry.kind != "SpellData" {
                    continue;
                }
                if !local.insert((bucket, entry.kind.clone(), entry.name.clone())) {
                    blocked.insert(entry.name.clone());
                    self.diagnostics.push(format!(
                        "Ambiguous SpellData {} in {}",
                        entry.name, doc.provider
                    ));
                }
                if let Some(parent) = &entry.parent {
                    if parent == &entry.name {
                        if !seen.contains(parent) {
                            blocked.insert(parent.clone());
                            self.diagnostics
                                .push(format!("Missing previous SpellData {parent}"));
                        }
                    } else {
                        children
                            .entry(parent.clone())
                            .or_default()
                            .insert(entry.name.clone());
                    }
                }
                seen.insert(entry.name.clone());
                entries.push((number, entry));
            }
        }
        // An incomplete dependency chain cannot supply a selectable value.
        // Keep its physical key visible without inventing a parent.
        for parent in children.keys().filter(|id| !seen.contains(*id)) {
            blocked.insert(parent.clone());
            self.diagnostics
                .push(format!("Missing parent SpellData {parent}"));
        }
        let mut pending = blocked.iter().cloned().collect::<Vec<_>>();
        while let Some(id) = pending.pop() {
            for child in children.remove(&id).unwrap_or_default() {
                if blocked.insert(child.clone()) {
                    pending.push(child)
                }
            }
        }
        let mut native = vec![Vec::new(); indexes.len()];
        let mut winners = BTreeMap::new();
        let mut paths = BTreeMap::new();
        for (number, entry) in entries {
            if (entry.kind == "SpellList" && invalid_lists.contains(&entry.name))
                || (entry.kind == "SpellData" && blocked.contains(&entry.name))
            {
                continue;
            }
            let doc = &sources[number];
            let idx = positions[&doc.provider];
            let op = entry.define(&doc.text);
            paths.insert(
                (doc.provider.clone(), native[idx].len() as u64),
                doc.path.clone(),
            );
            winners.insert(op.record.clone(), (number, entry));
            native[idx].push(op);
        }
        for (index, mut ops) in indexes.iter_mut().zip(native) {
            if !ops.is_empty() {
                for (id, sha) in [(SPELL, &digest), (LIST, &list_digest)] {
                    if index.package != OWNER
                        && ops.iter().any(|op| op.record.schema == id)
                        && index
                            .requires
                            .insert(id.into(), sha.clone())
                            .is_some_and(|pin| pin != *sha)
                    {
                        return Err(invalid(format!("Incompatible {id} contract")));
                    }
                }
                ops.append(&mut index.operations);
                for (n, op) in ops.iter_mut().enumerate() {
                    op.ordinal = n as u64
                }
                index.operations = ops;
            }
            if index.build.is_empty() {
                let mut hash = Sha256::new();
                hash.update(index.package.as_bytes());
                for doc in sources.iter().filter(|d| d.provider == index.package) {
                    hash.update(Sha256::digest(doc.path.as_bytes()));
                    hash.update(Sha256::digest(doc.text.as_bytes()));
                }
                index.build = format!("{:x}", hash.finalize());
            }
        }
        Ok((
            indexes,
            Projection {
                sources,
                winners,
                paths,
                definitions,
                diagnostics: self.diagnostics,
            },
        ))
    }
}

impl Projection {
    pub fn finish(mut self, indexes: Vec<Index>, choices: &[Decision]) -> io::Result<Plan> {
        let mut edits = BTreeSet::new();
        let Self {
            mut sources,
            winners,
            paths,
            definitions,
            ..
        } = self;
        for index in &indexes {
            for op in &index.operations {
                if matches!(op.record.schema.as_str(), SPELL | LIST)
                    && !paths.contains_key(&(index.package.clone(), op.ordinal))
                {
                    if op.path.len() != 1 || matches!(op.action, Action::Delete) {
                        return Err(invalid("Native spells require an explicit field edit"));
                    }
                    edits.insert((op.record.clone(), op.path[0].clone()));
                }
            }
        }
        let mut resolution = resolve(&indexes, choices)?;
        for (key, record) in &resolution.records {
            if !matches!(key.schema.as_str(), SPELL | LIST) {
                continue;
            }
            for selected in &record.overrides {
                edits.insert((key.clone(), selected.decision.path[0].clone()));
            }
            let field = if key.schema == LIST {
                "Spells"
            } else {
                "ContainerSpells"
            };
            if let Some(list) = record
                .value
                .as_ref()
                .and_then(|v| v.get(field))
                .and_then(Value::as_array)
            {
                for id in list.iter().filter_map(Value::as_str) {
                    let target = self::key(id);
                    if !resolution.records.contains_key(&target) {
                        let msg = format!("{}.{field} references missing {id}", key.id);
                        if edits.contains(&(key.clone(), field.into())) {
                            return Err(invalid(msg));
                        }
                        self.diagnostics.push(msg);
                    } else {
                        resolution
                            .references
                            .entry(target)
                            .or_default()
                            .insert(key.clone());
                    }
                }
            }
        }
        let mut ranges = BTreeMap::<usize, Vec<_>>::new();
        for (key, field) in edits {
            let (number, entry) = winners
                .get(&key)
                .ok_or_else(|| invalid(format!("Missing native definition for {}", key.id)))?;
            let doc = &sources[*number];
            let trace = resolution.explain(&key, std::slice::from_ref(&field))?;
            if trace.reason == Reason::Inherited || trace.reason == Reason::Absent {
                continue;
            }
            let value = trace
                .result
                .ok_or_else(|| invalid("Cannot remove native spell field"))?;
            let (range, replacement) = parse::patch(entry, &doc.text, &field, value)?;
            if doc.text[range.clone()] != replacement {
                ranges
                    .entry(*number)
                    .or_default()
                    .push((range, replacement));
            }
        }
        let mut files = BTreeMap::new();
        let mut originals = BTreeMap::new();
        for (number, mut changes) in ranges {
            let doc = &mut sources[number];
            originals.insert(
                doc.path.clone(),
                format!("{:x}", Sha256::digest(doc.text.as_bytes())),
            );
            changes.sort_by_key(|(range, _)| range.start);
            for (range, replacement) in changes.into_iter().rev() {
                doc.text.replace_range(range, &replacement);
            }
            files.insert(doc.path.clone(), std::mem::take(&mut doc.text).into_bytes());
        }
        Ok(Plan {
            originals,
            indexes,
            resolution,
            files,
            diagnostics: self.diagnostics,
            definitions,
            paths,
        })
    }
}
