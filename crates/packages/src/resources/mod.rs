//! Static package index and schema-directed composition in content order.
use crate::{cbor, invalid, path};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

pub mod prepare;
mod resolve;
pub use resolve::*;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub package: String,
    /// Digest of the build inputs, independent of the enclosing ZIP.
    pub build: String,
    #[serde(default)]
    pub variant: String,
    #[serde(default)]
    pub files: Vec<File>,
    #[serde(default)]
    pub schemas: Vec<Schema>,
    #[serde(default)]
    pub requires: BTreeMap<String, String>,
    #[serde(default)]
    pub operations: Vec<Operation>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub member: String,
    pub role: String,
    pub path: Option<String>,
    pub length: u64,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    /// publisher/package/type
    pub id: String,
    pub directory: String,
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub path: Vec<String>,
    pub kind: Kind,
    #[serde(default)]
    pub list: bool,
    /// Validate the composed list, including replacements and insertions.
    #[serde(default)]
    pub unique: bool,
    #[serde(default)]
    pub required: bool,
    pub unit: Option<String>,
    pub reference: Option<String>,
    pub reset: Option<Value>,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Text,
    Integer,
    Number,
    Boolean,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub schema: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Native {
    pub scope: String,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub record: Key,
    pub native: Option<Native>,
    pub ordinal: u64,
    #[serde(default)]
    pub path: Vec<String>,
    pub original: Option<Value>,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Create {
        value: Value,
    },
    Replace {
        value: Value,
    },
    /// A Stats definition with an optional parent. Self means the preceding definition.
    Define {
        using: Option<String>,
        value: Value,
    },
    Set {
        value: Value,
    },
    Reset,
    Delete,
    Add {
        value: Value,
    },
    Append {
        value: Value,
    },
    Remove {
        value: Value,
    },
    InsertBefore {
        anchor: Value,
        value: Value,
    },
    InsertAfter {
        anchor: Value,
        value: Value,
    },
}

fn digest(value: &impl Serialize) -> io::Result<String> {
    Ok(format!("{:x}", Sha256::digest(cbor::encode(value)?)))
}

fn check_digest(s: &str) -> io::Result<()> {
    if s.len() != 64
        || !s
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(invalid("Expected lowercase SHA-256"));
    }
    Ok(())
}

fn name(s: &str) -> io::Result<()> {
    if s.trim().is_empty() || s.chars().any(char::is_control) {
        return Err(invalid("Missing or invalid resource name"));
    }
    Ok(())
}

fn owner(id: &str) -> io::Result<&str> {
    let (package, kind) = id
        .rsplit_once('/')
        .ok_or_else(|| invalid("Missing type owner"))?;
    crate::id(package)?;
    path::component(kind)?;
    Ok(package)
}

impl Index {
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        self.validate()?;
        cbor::encode(self)
    }
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let index: Self = cbor::decode(bytes)?;
        index.validate()?;
        Ok(index)
    }
    pub fn validate(&self) -> io::Result<()> {
        crate::id(&self.package)?;
        check_digest(&self.build)?;
        let mut members = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for file in &self.files {
            path::relative(&file.member)?;
            name(&file.role)?;
            check_digest(&file.digest)?;
            let member = file.member.to_lowercase();
            if matches!(
                member.as_str(),
                "manifest.toml" | "index.cbor" | "index.lspk"
            ) || !members.insert(member)
            {
                return Err(invalid(format!(
                    "Reserved or duplicate member {}",
                    file.member
                )));
            }
            if let Some(p) = &file.path {
                path::relative(p)?;
                if !paths.insert(p.to_lowercase()) {
                    return Err(invalid(format!("Duplicate game path {p}")));
                }
            }
        }
        let mut types = BTreeSet::new();
        for schema in &self.schemas {
            if owner(&schema.id)? != self.package || !types.insert(&schema.id) {
                return Err(invalid(format!(
                    "Duplicate or foreign schema {}",
                    schema.id
                )));
            }
            schema.validate()?;
        }
        for (id, sha) in &self.requires {
            if owner(id)? == self.package {
                return Err(invalid(format!("Owner must supply {id}")));
            }
            check_digest(sha)?;
        }
        for schema in &self.schemas {
            for id in schema.fields.iter().filter_map(|f| f.reference.as_ref()) {
                if !types.contains(id) && !self.requires.contains_key(id) {
                    return Err(invalid(format!("Undeclared reference type {id}")));
                }
            }
        }
        let mut last = None;
        for op in &self.operations {
            let k = &op.record;
            name(&k.id)?;
            if let Some(n) = &op.native {
                name(&n.scope)?;
                name(&n.key)?;
            }
            if !types.contains(&k.schema) && !self.requires.contains_key(&k.schema) {
                return Err(invalid(format!("Undeclared resource type {}", k.schema)));
            }
            if last.is_some_and(|n| n >= op.ordinal) {
                return Err(invalid("Operation ordinals must increase within a build"));
            }
            last = Some(op.ordinal);
            if let Some(s) = self.schemas.iter().find(|s| s.id == k.schema) {
                s.check(op)?;
            }
        }
        Ok(())
    }
}

impl Field {
    fn item(&self, value: &Value) -> io::Result<()> {
        let valid = match self.kind {
            Kind::Text => value.is_string(),
            Kind::Integer => value.is_i64(),
            Kind::Number => value.is_i64() || value.is_f64(),
            Kind::Boolean => value.is_boolean(),
        };
        if !valid
            || value
                .as_f64()
                .is_some_and(|n| self.min.is_some_and(|m| n < m) || self.max.is_some_and(|m| n > m))
        {
            return Err(invalid(format!(
                "Invalid {:?} value for {:?}",
                self.kind, self.path
            )));
        }
        Ok(())
    }
    fn check(&self, value: &Value) -> io::Result<()> {
        if self.list {
            for v in value
                .as_array()
                .ok_or_else(|| invalid(format!("Expected list {:?}", self.path)))?
            {
                self.item(v)?;
            }
            Ok(())
        } else {
            self.item(value)
        }
    }
}

fn at<'a>(mut value: &'a Value, path: &[String]) -> Option<&'a Value> {
    for segment in path {
        value = value.get(segment)?;
    }
    Some(value)
}

impl Schema {
    pub fn digest(&self) -> io::Result<String> {
        self.validate()?;
        digest(self)
    }
    fn validate(&self) -> io::Result<()> {
        owner(&self.id)?;
        path::component(&self.directory)?;
        let mut paths = BTreeSet::new();
        for f in &self.fields {
            if f.path.is_empty() || f.path.len() > 64 || !paths.insert(&f.path) {
                return Err(invalid(format!("Invalid or duplicate field {:?}", f.path)));
            }
            for s in &f.path {
                name(s)?;
            }
            if f.unique && !f.list
                || f.reference.is_some() && f.kind != Kind::Text
                || (f.min.is_some() || f.max.is_some())
                    && !matches!(f.kind, Kind::Integer | Kind::Number)
                || f.min.zip(f.max).is_some_and(|(a, b)| a > b)
                || f.min.into_iter().chain(f.max).any(|v| !v.is_finite())
            {
                return Err(invalid(format!("Invalid constraints for {:?}", f.path)));
            }
            if let Some(v) = &f.reset {
                f.check(v)?;
            }
        }
        let paths = paths.into_iter().collect::<Vec<_>>();
        if paths.windows(2).any(|p| p[1].starts_with(p[0])) {
            return Err(invalid("A field cannot contain another field"));
        }
        Ok(())
    }
    fn field(&self, path: &[String]) -> io::Result<&Field> {
        self.fields
            .iter()
            .find(|f| f.path == path)
            .ok_or_else(|| invalid(format!("Unknown field {path:?} in {}", self.id)))
    }
    fn object(&self, value: &Value, path: &mut Vec<String>) -> io::Result<()> {
        for (key, v) in value
            .as_object()
            .ok_or_else(|| invalid("Expected resource object"))?
        {
            path.push(key.clone());
            if v.is_object()
                && self
                    .fields
                    .iter()
                    .any(|f| f.path.len() > path.len() && f.path.starts_with(path))
            {
                self.object(v, path)?;
            } else {
                self.field(path)?.check(v)?;
            }
            path.pop();
        }
        Ok(())
    }
    /// Validate one contribution against its owner's field definitions without
    /// assuming that referenced records or generated inputs already exist.
    pub fn check(&self, op: &Operation) -> io::Result<()> {
        if self.id != op.record.schema {
            return Err(invalid("Operation belongs to another schema"));
        }
        use Action::*;
        if op.path.is_empty() {
            if let Some(v) = &op.original {
                self.object(v, &mut vec![])?;
            }
            return match &op.action {
                Create { value } | Replace { value } | Define { value, .. } => {
                    self.object(value, &mut vec![])
                }
                Delete => Ok(()),
                _ => Err(invalid("Expected a field path")),
            };
        }
        let f = self.field(&op.path)?;
        if let Some(v) = &op.original {
            f.check(v)?;
        }
        match &op.action {
            Set { value } => f.check(value),
            Reset if f.reset.is_some() => Ok(()),
            Delete => Ok(()),
            Add { value } | Append { value } | Remove { value } if f.list => f.item(value),
            InsertBefore { value, anchor } | InsertAfter { value, anchor } if f.list => {
                f.item(anchor)?;
                f.item(value)
            }
            _ => Err(invalid(format!("Unsupported operation on {:?}", op.path))),
        }
    }
}
