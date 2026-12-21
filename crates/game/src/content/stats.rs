//! Validated edits to named native spell resources and class progressions.
use super::*;

mod progression;

pub(crate) use gatekit_packages::changes::Target;

use std::ops::Range;

struct Field {
    name: String,
    original: Value,
    value: Range<usize>,
}
struct Record {
    file: String,
    fields: Vec<Field>,
}

/// The supported archive set is deliberately narrow. Byte ranges point into
/// immutable validated UTF-8 so other rows, comments and inherited data survive.
#[derive(Default)]
pub(crate) struct Database {
    files: BTreeMap<String, String>,
    records: BTreeMap<Target, Record>,
    duplicates: BTreeSet<Target>,
    minimum_choices: BTreeMap<String, usize>,
    names: BTreeSet<String>,
}

impl Database {
    pub fn open(data: &Path) -> io::Result<Self> {
        let mut db = Self::default();
        let mut remaining = 64usize << 20;
        let mut archives = vec![
            "Shared.pak".to_owned(),
            "Gustav.pak".into(),
            "GustavX.pak".into(),
        ];
        for path in entries(data)? {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with("Patch") && name.ends_with(".pak") {
                archives.push(name.into())
            }
        }
        for name in archives {
            let path = data.join(name);
            if !path.try_exists()? {
                continue;
            }
            let mut pak = Archive::open(&profile::resolve(&path)?)?;
            let members = pak
                .names()
                .filter(|name| Self::supported(name))
                .map(str::to_owned)
                .collect::<Vec<_>>();
            for member in members {
                let bytes = pak.read_bounded(&member, remaining.min(archive::MAX))?;
                remaining -= bytes.len();
                let text = String::from_utf8(bytes).map_err(io::Error::other)?;
                db.index(&member, text)
                    .map_err(|e| fail(&format!("{member}: {e}")))?;
            }
        }
        if db.files.is_empty() {
            return Err(fail("No supported stock resources found"));
        }
        Ok(db)
    }

    fn supported(path: &str) -> bool {
        let Some((module, file)) = path.strip_prefix("Public/").and_then(|s| s.split_once('/'))
        else {
            return false;
        };
        if !matches!(
            module,
            "Shared" | "SharedDev" | "Gustav" | "GustavDev" | "GustavX" | "Honour" | "HonourX"
        ) {
            return false;
        }
        file == "Lists/SpellLists.lsx"
            || file == "Progressions/Progressions.lsx"
            || file
                .strip_prefix("Stats/Generated/Data/Spell_")
                .and_then(|s| s.strip_suffix(".txt"))
                .is_some_and(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    }

    fn index(&mut self, file: &str, text: String) -> io::Result<()> {
        if !Self::supported(file) {
            return Err(fail("Unsupported stock resource"));
        }
        if let Some(previous) = self.files.get(file) {
            if previous == &text {
                return Ok(());
            }
            return Err(fail("Different stock archives define the same resource"));
        }
        let found = if file.ends_with("/Progressions.lsx") {
            progression::parse(&text)?
        } else if file.ends_with(".lsx") {
            lists(&text)?
        } else {
            spells(&text)?
        };
        for (target, fields) in found {
            if let Target::SpellData(name) = &target {
                self.names.insert(name.clone());
            }
            if let Target::SpellList(uuid) = &target {
                let size = distinct_spells(&fields[0].original);
                self.minimum_choices
                    .entry(uuid.clone())
                    .and_modify(|n| *n = (*n).min(size))
                    .or_insert(size);
            }
            let record = Record {
                file: file.into(),
                fields,
            };
            if self.records.insert(target.clone(), record).is_some() {
                self.duplicates.insert(target);
            }
        }
        self.files.insert(file.into(), text);
        Ok(())
    }

    fn record(&self, target: &Target) -> io::Result<&Record> {
        if self.duplicates.contains(target) {
            return Err(fail(&format!("Ambiguous stock record {target:?}")));
        }
        self.records
            .get(target)
            .ok_or_else(|| fail(&format!("Unknown stock record {target:?}")))
    }

    pub fn base(&self, target: &Target) -> io::Result<Value> {
        let record = self.record(target)?;
        if matches!(target, Target::Progression(_)) && record.fields.is_empty() {
            return Err(fail("Class progression has no editable spell selectors"));
        }
        Ok(match target {
            Target::SpellList(_) => record.fields[0].original.clone(),
            Target::SpellData(_) | Target::Progression(_) => record
                .fields
                .iter()
                .map(|f| (f.name.clone(), f.original.clone()))
                .collect(),
        })
    }

    pub fn validate_change(&self, target: &Target, value: &Value) -> io::Result<()> {
        let record = self.record(target)?;
        match target {
            Target::SpellList(_) => {
                let entries = value
                    .as_array()
                    .ok_or_else(|| fail("SpellList requires a list of spell names"))?;
                if entries.len() > 16384 {
                    return Err(fail("SpellList exceeds 16384 entries"));
                }
                for entry in entries {
                    let name = entry
                        .as_str()
                        .ok_or_else(|| fail("Expected a SpellData reference"))?;
                    if !self.names.contains(name)
                        || name.contains([';', '<', '>', '&', '"', '\'', '\n', '\r'])
                    {
                        return Err(fail(&format!(
                            "Unknown or invalid SpellData reference {name}"
                        )));
                    }
                }
            }
            Target::SpellData(_) => {
                let fields = value
                    .as_object()
                    .ok_or_else(|| fail("SpellData requires a record"))?;
                if fields.len() != record.fields.len() {
                    return Err(fail("Cannot add or remove native SpellData fields"));
                }
                for field in &record.fields {
                    let supplied = fields
                        .get(&field.name)
                        .ok_or_else(|| fail(&format!("Missing SpellData field {}", field.name)))?;
                    if supplied != &field.original && !valid_value(&field.name, supplied) {
                        return Err(fail(&format!(
                            "Invalid value for SpellData field {}",
                            field.name
                        )));
                    }
                }
            }
            Target::Progression(_) => progression::validate(self, record, value)?,
        }
        Ok(())
    }

    /// Both inspection and publication check the final references, byte
    /// ranges and output sizes. Only publication constructs replacement files.
    pub(super) fn prepare<'a>(
        &'a self,
        edits: impl IntoIterator<Item = (&'a Target, &'a Value)>,
    ) -> Result<Plan<'a>, Problems> {
        let edits = edits.into_iter().collect::<Vec<_>>();
        let lists = edits
            .iter()
            .filter_map(|(target, value)| match target {
                Target::SpellList(id) => Some((id.as_str(), distinct_spells(value))),
                _ => None,
            })
            .collect();
        let mut faults = Problems::new();
        let mut plan = Plan::default();
        for (target, value) in edits {
            if let Err(error) = self.validate_change(target, value) {
                faults.insert(target.clone(), error.to_string());
                continue;
            }
            let record = &self.records[target];
            progression::check_counts(self, target, record, value, &lists, &mut faults);
            for field in &record.fields {
                let supplied = match target {
                    Target::SpellList(_) => value,
                    Target::SpellData(_) | Target::Progression(_) => &value[&field.name],
                };
                if supplied == &field.original {
                    continue;
                }
                let replacement = if let Some(items) = supplied.as_array() {
                    items
                        .iter()
                        .map(|v| v.as_str().unwrap())
                        .collect::<Vec<_>>()
                        .join(";")
                } else if let Some(uuid) = supplied.as_str() {
                    uuid.to_ascii_lowercase()
                } else {
                    supplied.to_string()
                };
                let file = plan
                    .0
                    .entry(record.file.as_str())
                    .or_insert_with(|| FileEdits {
                        source: &self.files[&record.file],
                        patches: Vec::new(),
                    });
                file.patches.push(Patch {
                    target,
                    span: field.value.clone(),
                    replacement,
                });
            }
        }
        for (path, file) in &mut plan.0 {
            file.patches.sort_by_key(|p| p.span.start);
            let mut previous = 0;
            let mut length = 0;
            for patch in &file.patches {
                if patch.span.start < previous {
                    faults.insert(
                        patch.target.clone(),
                        format!("Overlapping native edits in {path}"),
                    );
                    break;
                }
                length += patch.span.start - previous + patch.replacement.len();
                previous = patch.span.end;
            }
            if length + file.source.len() - previous > archive::MAX {
                for patch in &file.patches {
                    faults.insert(
                        patch.target.clone(),
                        format!("Oversized native resource output {path}"),
                    );
                }
            }
        }
        if faults.is_empty() {
            Ok(plan)
        } else {
            Err(faults)
        }
    }

    #[cfg(test)]
    fn encode<'a>(
        &'a self,
        edits: impl IntoIterator<Item = (&'a Target, &'a Value)>,
    ) -> io::Result<BTreeMap<String, Vec<u8>>> {
        self.prepare(edits)
            .map(|plan| plan.files().collect())
            .map_err(|errors| fail(&format!("{errors:?}")))
    }
}

pub(super) type Problems = BTreeMap<Target, String>;

struct Patch<'a> {
    target: &'a Target,
    span: Range<usize>,
    replacement: String,
}
struct FileEdits<'a> {
    source: &'a str,
    patches: Vec<Patch<'a>>,
}

#[derive(Default)]
pub(super) struct Plan<'a>(BTreeMap<&'a str, FileEdits<'a>>);

impl Plan<'_> {
    pub(super) fn files(self) -> impl Iterator<Item = (String, Vec<u8>)> {
        self.0.into_iter().map(|(name, file)| {
            let mut next = String::with_capacity(file.source.len());
            let mut previous = 0;
            for patch in file.patches {
                next.push_str(&file.source[previous..patch.span.start]);
                next.push_str(&patch.replacement);
                previous = patch.span.end;
            }
            next.push_str(&file.source[previous..]);
            (format!("Data/{name}"), next.into_bytes())
        })
    }
}

fn distinct_spells(list: &Value) -> usize {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>()
        .len()
}

fn valid_value(field: &str, value: &Value) -> bool {
    match field {
        "Level" => value.as_u64().is_some_and(|v| v <= 9),
        "AmountOfTargets" | "ProjectileCount" => {
            value.as_u64().is_some_and(|v| (1..=64).contains(&v))
        }
        "TargetRadius" | "AreaRadius" => value.as_f64().is_some_and(|v| (0.0..=150.0).contains(&v)),
        _ => false,
    }
}

type Parsed = Vec<(Target, Vec<Field>)>;

/// Keep native list validation and byte boundaries identical for stock,
/// imported and mixed sources.
pub(crate) fn spell_lists(text: &str) -> io::Result<Vec<gatekit_packages::stats::ListSpan>> {
    use gatekit_packages::stats::ListSpan;
    let doc = roxmltree::Document::parse(text).map_err(io::Error::other)?;
    let mut records = Vec::new();
    for row in doc
        .descendants()
        .filter(|n| n.has_tag_name("node") && n.attribute("id") == Some("SpellList"))
    {
        let attribute = |id: &str| -> io::Result<_> {
            let mut attrs = row
                .children()
                .filter(|n| n.has_tag_name("attribute") && n.attribute("id") == Some(id));
            let attr = attrs
                .next()
                .ok_or_else(|| fail(&format!("Missing SpellList {id}")))?;
            if attrs.next().is_some() {
                return Err(fail("Duplicate SpellList attribute"));
            }
            Ok(attr)
        };
        let id = attribute("UUID")?;
        let uuid = id
            .attribute("value")
            .filter(|id| valid_uuid(id))
            .ok_or_else(|| fail("Invalid SpellList UUID"))?;
        if id.attribute("type") != Some("guid") {
            return Err(fail("Unexpected SpellList UUID type"));
        }
        if !row
            .children()
            .any(|n| n.has_tag_name("attribute") && n.attribute("id") == Some("Spells"))
        {
            records.push(ListSpan {
                uuid: uuid.to_ascii_lowercase(),
                spells: None,
            });
            continue;
        }
        let spells = attribute("Spells")?;
        if spells.attribute("type") != Some("LSString") {
            return Err(fail("Unexpected SpellList attribute type"));
        }
        let refs = spells
            .attribute_node("value")
            .ok_or_else(|| fail("Missing SpellList value"))?;
        let value = refs.range_value();
        if text.get(value.clone()) != Some(refs.value()) {
            return Err(fail("Unsupported escaped SpellList value"));
        }
        records.push(ListSpan {
            uuid: uuid.to_ascii_lowercase(),
            spells: Some(value),
        });
    }
    Ok(records)
}

fn lists(text: &str) -> io::Result<Parsed> {
    spell_lists(text)?
        .into_iter()
        .map(|list| {
            let value = list
                .spells
                .ok_or_else(|| fail("Missing SpellList Spells"))?;
            let names = text[value.clone()]
                .split(';')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>();
            Ok((
                Target::SpellList(list.uuid),
                vec![Field {
                    name: "Spells".into(),
                    original: json!(names),
                    value,
                }],
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests;

fn spells(text: &str) -> io::Result<Parsed> {
    let mut records = Vec::new();
    let mut start = 0;
    let mut name = None;
    let mut typed = false;
    let mut fields = Vec::<Field>::new();
    for raw in text
        .split_inclusive('\n')
        .chain(std::iter::once("new entry \"\""))
    {
        let row = raw.trim().trim_start_matches('\u{feff}');
        if let Some(id) = row.strip_prefix("new entry ") {
            if let Some(previous) = name.take()
                && typed
            {
                records.push((Target::SpellData(previous), std::mem::take(&mut fields)));
            }
            fields.clear();
            typed = false;
            name = id
                .trim()
                .strip_prefix('"')
                .and_then(|id| id.strip_suffix('"'))
                .map(str::to_owned);
        } else if row.starts_with("type ") {
            typed = row.trim_start_matches("type ").trim() == "\"SpellData\"";
        } else if typed
            && let Some(data) = row.strip_prefix("data \"")
            && let Some((key, tail)) = data.split_once('"')
        {
            let Some(literal) = tail
                .trim()
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
            else {
                start += raw.len();
                continue;
            };
            let number = match key {
                "Level" | "AmountOfTargets" | "ProjectileCount" => {
                    literal.parse::<u64>().map(Value::from).ok()
                }
                "TargetRadius" | "AreaRadius" => literal
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(Value::from),
                _ => None,
            };
            if let Some(original) = number {
                if fields.iter().any(|f| f.name == key) {
                    return Err(fail(&format!(
                        "Repeated numeric SpellData field {key} in {name:?}"
                    )));
                }
                let end = start + raw.trim_end().len() - 1;
                let value = end - literal.len()..end;
                if text.get(value.clone()) != Some(literal) {
                    return Err(fail("Invalid numeric SpellData field span"));
                }
                fields.push(Field {
                    name: key.into(),
                    original,
                    value,
                });
            }
        }
        start += raw.len();
    }
    Ok(records)
}
