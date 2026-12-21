use super::*;
use std::ops::Range;

#[derive(Debug, Default)]
pub(super) struct Entry {
    pub kind: String,
    pub name: String,
    pub parent: Option<String>,
    pub values: BTreeMap<String, Range<usize>>,
    pub ambiguous: BTreeSet<String>,
    pub tail: usize,
}

fn word<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(keyword)?;
    rest.starts_with(char::is_whitespace)
        .then(|| rest.trim_start())
}

fn quoted(text: &str) -> Option<(&str, &str)> {
    let (v, rest) = text.strip_prefix('"')?.split_once('"')?;
    Some((v, rest.trim_start()))
}

/// Index the byte range of each value, retaining the source verbatim.
/// Expressions are opaque. Unknown declarations never become editable.
pub(super) fn parse(text: &str) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::<Entry>::new();
    let mut offset = 0;
    for raw in text.split_inclusive('\n') {
        offset += raw.len();
        let line = raw.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if let Some(rest) = word(line, "new") {
            let Some(rest) = word(rest, "entry") else {
                entries.push(Entry::default());
                continue;
            };
            let name = quoted(rest)
                .ok_or_else(|| invalid("Malformed Stats entry"))?
                .0;
            if entries.len() >= 131072 {
                return Err(invalid("Stats entry budget exceeded"));
            }
            entries.push(Entry {
                name: name.into(),
                tail: offset,
                ..Default::default()
            });
            continue;
        }
        let Some(entry) = entries.last_mut().filter(|e| !e.name.is_empty()) else {
            continue;
        };
        entry.tail = offset;
        if let Some((kind, _)) = word(line, "type").and_then(quoted) {
            if !entry.kind.is_empty() {
                return Err(invalid(format!("Duplicate Stats type for {}", entry.name)));
            }
            entry.kind = kind.into();
        } else if let Some((parent, _)) = word(line, "using").and_then(quoted) {
            if entry.parent.replace(parent.into()).is_some() {
                return Err(invalid(format!(
                    "Duplicate Stats parent for {}",
                    entry.name
                )));
            }
        } else if let Some((field, rest)) = word(line, "data").and_then(quoted)
            && FIELDS.contains(&field)
        {
            let (value, suffix) = quoted(rest)
                .ok_or_else(|| invalid(format!("Malformed {field} for {}", entry.name)))?;
            if !suffix.is_empty() && !suffix.starts_with("//") {
                entry.ambiguous.insert(field.into());
            }
            let start = value.as_ptr() as usize - text.as_ptr() as usize;
            if entry
                .values
                .insert(field.into(), start..start + value.len())
                .is_some()
            {
                entry.ambiguous.insert(field.into());
            }
        }
    }
    entries.retain(|e| !e.kind.is_empty() && !e.name.is_empty());
    Ok(entries)
}

impl Entry {
    pub fn define(&self, text: &str) -> Operation {
        let value = self
            .values
            .iter()
            .map(|(field, range)| {
                let raw = &text[range.clone()];
                let v = if matches!(field.as_str(), "ContainerSpells" | "Spells") {
                    Value::Array(
                        raw.split(';')
                            .filter(|s| !s.is_empty())
                            .map(Value::from)
                            .collect(),
                    )
                } else {
                    Value::from(raw)
                };
                (field.clone(), v)
            })
            .collect();
        Operation {
            record: if self.kind == "SpellList" {
                Key {
                    schema: LIST.into(),
                    id: self.name.clone(),
                }
            } else {
                key(&self.name)
            },
            native: Some(Native {
                scope: self.kind.clone(),
                key: self.name.clone(),
            }),
            action: Action::Define {
                using: self.parent.clone(),
                value,
            },
            path: vec![],
            original: None,
            ordinal: 0,
        }
    }
}

pub(super) fn patch(
    entry: &Entry,
    text: &str,
    field: &str,
    value: &Value,
) -> io::Result<(Range<usize>, String)> {
    if entry.ambiguous.contains(field) {
        return Err(invalid(format!("Ambiguous {}.{field}", entry.name)));
    }
    let encoded = match value {
        Value::String(s) => s.clone(),
        Value::Array(list) if matches!(field, "ContainerSpells" | "Spells") => list
            .iter()
            .map(|item| {
                item.as_str()
                    .filter(|s| !s.is_empty() && !s.contains([';', '<', '>', '&', '\'']))
                    .ok_or_else(|| invalid("Invalid spell reference"))
            })
            .collect::<io::Result<Vec<_>>>()?
            .join(";"),
        _ => return Err(invalid("Unsupported native field value")),
    };
    if encoded.contains('"') || encoded.chars().any(char::is_control) {
        return Err(invalid("Unsafe Stats field text"));
    }
    if let Some(range) = entry.values.get(field) {
        return Ok((range.clone(), encoded));
    }
    if entry.kind == "SpellList" {
        return Err(invalid(
            "Missing SpellList attribute cannot be edited in place",
        ));
    }
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let prefix = if text[..entry.tail].ends_with('\n') {
        ""
    } else {
        newline
    };
    Ok((
        entry.tail..entry.tail,
        format!("{prefix}data \"{field}\" \"{encoded}\"{newline}"),
    ))
}
