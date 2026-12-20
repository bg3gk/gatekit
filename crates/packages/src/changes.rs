//! Validate and apply explicit changes to authored resources.
use crate::{invalid as fail, path};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;

pub fn valid_uuid(s: &str) -> bool {
    s.len() == 36
        && s != "00000000-0000-0000-0000-000000000000"
        && s.bytes().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Target {
    SpellData(String),
    SpellList(String),
    Progression(String),
}

impl Target {
    pub fn parse(path: &str) -> io::Result<Option<Self>> {
        if let Some(name) = path.strip_prefix("SpellData/") {
            if name.is_empty()
                || name.len() > 256
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(fail("Invalid SpellData name"));
            }
            return Ok(Some(Self::SpellData(name.into())));
        }
        if let Some(uuid) = path.strip_prefix("SpellList/") {
            if !valid_uuid(uuid) {
                return Err(fail("Invalid SpellList UUID"));
            }
            return Ok(Some(Self::SpellList(uuid.to_ascii_lowercase())));
        }
        if let Some(uuid) = path.strip_prefix("Progression/") {
            if !valid_uuid(uuid) {
                return Err(fail("Invalid Progression UUID"));
            }
            return Ok(Some(Self::Progression(uuid.to_ascii_lowercase())));
        }
        Ok(None)
    }
}

pub fn kind(name: &str) -> Option<Kind> {
    let (path, ext) = name.rsplit_once('.')?;
    if !path.to_ascii_lowercase().starts_with("data/public/") {
        return None;
    }
    match ext.to_ascii_lowercase().as_str() {
        "dds" | "png" | "webp" => Some(Kind::Texture),
        "gr2" => Some(Kind::Model),
        "wem" | "bnk" => Some(Kind::Sound),
        _ => None,
    }
}

pub fn is_asset(name: &str) -> bool {
    kind(name).is_some()
}

pub fn compatible(target: &str, input: &str, declared: Kind) -> bool {
    let Some(ext) = target.rsplit_once('.').map(|(_, ext)| ext) else {
        return false;
    };
    let expected = if declared == Kind::Icon {
        Kind::Texture
    } else {
        declared
    };
    kind(target) == Some(expected)
        && input
            .rsplit_once('.')
            .is_some_and(|(_, other)| ext.eq_ignore_ascii_case(other))
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Configuration,
    Record,
    List,
    Texture,
    Icon,
    Model,
    Sound,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, Eq, PartialEq)]
pub enum Operation {
    Replace,
    Set,
    Add,
    Remove,
    Append,
    InsertBefore,
    InsertAfter,
    Merge,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Changes {
    change: Vec<Change>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub target: String,
    pub kind: Kind,
    pub operation: Operation,
    pub value: Value,
    pub field: Option<String>,
    pub anchor: Option<String>,
}

impl Change {
    pub fn check(&self) -> io::Result<()> {
        use Kind::*;
        use Operation::*;
        let native = Target::parse(&self.target)?;
        if native.is_none() {
            // Non-native targets are restricted to Data/Public below.
            path::package_target(&self.target, |_| false)?;
        }
        let target = self.target.to_ascii_lowercase();
        if native.is_none()
            && (!self.target.starts_with("Data/Public/") || target.ends_with(".pak"))
        {
            return Err(fail(
                "Patch targets must be loose resources under Data/Public",
            ));
        }
        let json = native.is_none() && target.ends_with(".json");
        let valid = match self.kind {
            Configuration | Record => {
                (json
                    || (self.kind == Record
                        && matches!(native, Some(Target::SpellData(_) | Target::Progression(_)))
                        && self.operation != Replace))
                    && match self.operation {
                        Replace | Merge => self.value.is_object(),
                        Set => self.field.as_ref().is_some_and(|v| !v.trim().is_empty()),
                        _ => false,
                    }
            }
            List => {
                (json || matches!(native, Some(Target::SpellList(_))))
                    && match self.operation {
                        Replace => self
                            .value
                            .as_array()
                            .is_some_and(|a| a.iter().all(Value::is_string)),
                        Add | Remove | Append | InsertBefore | InsertAfter => {
                            self.value.is_string()
                        }
                        _ => false,
                    }
            }
            Texture | Icon | Model | Sound => {
                self.operation == Replace
                    && self
                        .value
                        .as_str()
                        .is_some_and(|input| compatible(&self.target, input, self.kind))
            }
        };
        if !valid
            || (self.field.is_some() != (self.operation == Set))
            || (self.anchor.is_some() != matches!(self.operation, InsertBefore | InsertAfter))
        {
            return Err(fail(format!(
                "Unsupported {:?} for {:?}: {}",
                self.operation, self.kind, self.target
            )));
        }
        Ok(())
    }
    pub fn file(&self) -> Option<&str> {
        matches!(
            self.kind,
            Kind::Texture | Kind::Icon | Kind::Model | Kind::Sound
        )
        .then(|| self.value.as_str())
        .flatten()
    }
    pub fn apply(&self, current: &mut Value) -> io::Result<()> {
        use Operation::*;
        match self.operation {
            Replace => *current = self.value.clone(),
            Set => set(current, self.field.as_deref().unwrap(), &self.value)?,
            Merge => {
                let mut candidate = current.clone();
                for (field, value) in self.value.as_object().unwrap() {
                    set(&mut candidate, field, value)?;
                }
                *current = candidate;
            }
            operation => {
                let items = current
                    .as_array_mut()
                    .ok_or_else(|| fail("A list must be declared before editing"))?;
                match operation {
                    Add => {
                        if !items.contains(&self.value) {
                            items.push(self.value.clone())
                        }
                    }
                    Remove => items.retain(|item| item != &self.value),
                    Append => items.push(self.value.clone()),
                    InsertBefore | InsertAfter => {
                        let mut pos = items
                            .iter()
                            .enumerate()
                            .filter(|(_, v)| v.as_str() == self.anchor.as_deref());
                        let (i, _) = pos.next().ok_or_else(|| fail("Missing insertion anchor"))?;
                        if pos.next().is_some() {
                            return Err(fail("Ambiguous insertion anchor"));
                        }
                        items.insert(
                            i + usize::from(operation == InsertAfter),
                            self.value.clone(),
                        );
                    }
                    _ => unreachable!(),
                }
            }
        }
        Ok(())
    }
}

fn set(current: &mut Value, field: &str, value: &Value) -> io::Result<()> {
    let target = current
        .get_mut(field)
        .ok_or_else(|| fail(format!("Undeclared field: {field}")))?;
    if std::mem::discriminant(target) != std::mem::discriminant(value) {
        return Err(fail(format!("Incompatible field type: {field}")));
    }
    if let Some(fields) = value.as_object() {
        for (key, child) in fields {
            set(target, key, child)?;
        }
    } else {
        *target = value.clone();
    }
    Ok(())
}

pub fn parse(bytes: &[u8]) -> io::Result<Vec<Change>> {
    let src = std::str::from_utf8(bytes).map_err(io::Error::other)?;
    let doc: Changes = toml::from_str(src).map_err(io::Error::other)?;
    if doc.change.is_empty() || doc.change.len() > 4096 {
        return Err(fail("Expected 1 to 4096 resource changes"));
    }
    for change in &doc.change {
        change.check()?;
    }
    Ok(doc.change)
}

pub fn inputs(bytes: &[u8]) -> io::Result<Vec<String>> {
    Ok(parse(bytes)?
        .iter()
        .filter_map(|c| c.file().map(str::to_owned))
        .collect())
}
